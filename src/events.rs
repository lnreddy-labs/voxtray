use crate::models::{StreamEvent, WebhookConfig, WebhookDelivery};
use crate::storage::Storage;
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{debug, warn};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

/// Broadcast channel carrying real-time events to WebSocket clients, SSE streams,
/// the system tray, and the webhook dispatcher.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<StreamEvent>,
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity);
        Self { tx }
    }

    pub fn publish(&self, event: StreamEvent) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<StreamEvent> {
        self.tx.subscribe()
    }

    pub fn sender(&self) -> broadcast::Sender<StreamEvent> {
        self.tx.clone()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }
}

/// Asynchronous webhook dispatcher with HMAC-SHA256 signing, exponential backoff retries,
/// and SQLite delivery audit logging.
#[derive(Clone)]
pub struct WebhookDispatcher {
    storage: Storage,
    http: reqwest::Client,
}

impl WebhookDispatcher {
    pub fn new(storage: Storage) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("voxtray-webhook/0.1")
            .build()
            .expect("failed to build webhook HTTP client");
        Self { storage, http }
    }

    /// Spawn a background worker that listens to `EventBus` and fans out matching
    /// events to all enabled registered webhooks.
    pub fn spawn_listener(&self, events: &EventBus) -> tokio::task::JoinHandle<()> {
        let mut rx = events.subscribe();
        let dispatcher = self.clone();

        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        // Never spam external webhooks with high-frequency audio level meters.
                        if matches!(event, StreamEvent::AudioLevel { .. }) {
                            continue;
                        }
                        dispatcher.dispatch_event(event).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "webhook dispatcher lagged behind event bus");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    }

    pub async fn dispatch_event(&self, event: StreamEvent) {
        let event_name = event.event_name().to_string();
        let webhooks = match self.storage.list_webhooks(true) {
            Ok(list) => list,
            Err(e) => {
                warn!(error = %e, "failed to load webhooks for dispatch");
                return;
            }
        };

        let matching: Vec<WebhookConfig> = webhooks
            .into_iter()
            .filter(|w| w.enabled && webhook_matches(&w.events, &event_name))
            .collect();

        if matching.is_empty() {
            return;
        }

        let envelope = serde_json::json!({
            "id": Uuid::new_v4(),
            "timestamp": Utc::now().to_rfc3339(),
            "event": event_name,
            "payload": event,
        });
        let body = match serde_json::to_vec(&envelope) {
            Ok(b) => b,
            Err(e) => {
                warn!(error = %e, "failed to serialize webhook envelope");
                return;
            }
        };

        for wh in matching {
            let disp = self.clone();
            let ev_name = event_name.clone();
            let payload = body.clone();
            tokio::spawn(async move {
                disp.deliver_with_retry(&wh, &ev_name, &payload).await;
            });
        }
    }

    pub async fn send_test(&self, wh: &WebhookConfig) -> WebhookDelivery {
        let envelope = serde_json::json!({
            "id": Uuid::new_v4(),
            "timestamp": Utc::now().to_rfc3339(),
            "event": "webhook.test",
            "payload": {
                "message": "Hello from VoxTray! Your proactive Jarvis webhook endpoint is connected."
            }
        });
        let body = serde_json::to_vec(&envelope).unwrap_or_default();
        self.deliver_with_retry(wh, "webhook.test", &body).await
    }

    async fn deliver_with_retry(
        &self,
        wh: &WebhookConfig,
        event_type: &str,
        body: &[u8],
    ) -> WebhookDelivery {
        let backoffs = [
            Duration::from_millis(0),
            Duration::from_millis(300),
            Duration::from_secs(1),
        ];

        let mut last_status: Option<u16> = None;
        let mut last_error: Option<String> = None;
        let mut success = false;
        let mut attempts: u32 = 0;

        let signature = wh
            .secret
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|secret| compute_hmac_sha256(secret, body));

        for delay in backoffs {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            attempts += 1;

            let mut req = self
                .http
                .post(&wh.url)
                .header("Content-Type", "application/json")
                .header("X-VoxTray-Event", event_type);

            if let Some(sig) = &signature {
                req = req.header("X-VoxTray-Signature-256", format!("sha256={sig}"));
            }

            match req.body(body.to_vec()).send().await {
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    last_status = Some(code);
                    if resp.status().is_success() {
                        success = true;
                        last_error = None;
                        debug!(webhook_id = %wh.id, url = %wh.url, event_type, code, "webhook delivered");
                        break;
                    } else {
                        let txt = resp.text().await.unwrap_or_default();
                        last_error = Some(format!("HTTP {code}: {}", truncate(&txt, 240)));
                    }
                }
                Err(e) => {
                    last_error = Some(e.to_string());
                }
            }
        }

        if !success {
            warn!(
                webhook_id = %wh.id,
                url = %wh.url,
                event_type,
                attempts,
                error = ?last_error,
                "webhook delivery failed after retries"
            );
        }

        let delivery = WebhookDelivery {
            id: Uuid::new_v4(),
            webhook_id: wh.id,
            event_type: event_type.to_string(),
            status_code: last_status,
            success,
            attempts,
            error: last_error,
            delivered_at: Utc::now(),
        };
        let _ = self.storage.record_webhook_delivery(&delivery);
        delivery
    }
}

pub fn compute_hmac_sha256(secret: &str, payload: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(payload);
    hex::encode(mac.finalize().into_bytes())
}

fn webhook_matches(subscribed: &[String], event_name: &str) -> bool {
    subscribed.is_empty()
        || subscribed
            .iter()
            .any(|e| e == "*" || e.eq_ignore_ascii_case(event_name))
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        format!("{}...", &s[..max])
    }
}
