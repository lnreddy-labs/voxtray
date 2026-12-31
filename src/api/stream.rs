use crate::api::SharedEngine;
use crate::models::StreamEvent;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::IntoResponse;
use futures_util::{SinkExt, Stream, StreamExt};
use serde::Deserialize;
use std::convert::Infallible;
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
pub struct StreamFilter {
    /// Only emit events belonging to this specific session UUID.
    pub session_id: Option<Uuid>,
    /// Include high-frequency `audio.level` metering events (defaults to false).
    pub include_levels: Option<bool>,
}

fn should_forward(event: &StreamEvent, filter: &StreamFilter) -> bool {
    if !filter.include_levels.unwrap_or(false) && matches!(event, StreamEvent::AudioLevel { .. }) {
        return false;
    }
    if let Some(target_sid) = filter.session_id {
        if let Some(ev_sid) = event.session_id() {
            if ev_sid != target_sid {
                return false;
            }
        }
    }
    true
}

/// Real-time WebSocket stream (`GET /api/v1/stream/ws`).
/// Also accepts simple client commands over WS JSON: `{"cmd": "ping"}`, `{"cmd": "status"}`.
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(engine): State<SharedEngine>,
    Query(filter): Query<StreamFilter>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, engine, filter))
}

async fn handle_ws(socket: WebSocket, engine: SharedEngine, filter: StreamFilter) {
    let (mut sender, mut receiver) = socket.split();
    let mut rx = engine.events.subscribe();

    // Send initial connection snapshot so subscribers immediately know current recording state.
    if let Ok(st) = engine.status().await {
        let hello = serde_json::json!({
            "event": "connected",
            "data": st,
        });
        let _ = sender.send(Message::Text(hello.to_string().into())).await;
    }

    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if !should_forward(&event, &filter) {
                            continue;
                        }
                        if let Ok(json) = serde_json::to_string(&event) {
                            if sender.send(Message::Text(json.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = receiver.next() => {
                match incoming {
                    Some(Ok(Message::Text(txt))) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) {
                            match val.get("cmd").and_then(|v| v.as_str()) {
                                Some("ping") => {
                                    let _ = sender
                                        .send(Message::Text(r#"{"event":"pong"}"#.into()))
                                        .await;
                                }
                                Some("status") => {
                                    if let Ok(st) = engine.status().await {
                                        let msg = serde_json::json!({"event": "status", "data": st});
                                        let _ = sender.send(Message::Text(msg.to_string().into())).await;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

/// Real-time Server-Sent Events stream (`GET /api/v1/stream/sse`).
pub async fn sse_handler(
    State(engine): State<SharedEngine>,
    Query(filter): Query<StreamFilter>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let rx = engine.events.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(move |item| {
        let should_keep = match item {
            Ok(ev) if should_forward(&ev, &filter) => {
                let name = ev.event_name();
                serde_json::to_string(&ev)
                    .ok()
                    .map(|data| Ok(SseEvent::default().event(name).data(data)))
            }
            _ => None,
        };
        futures_util::future::ready(should_keep)
    });

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("heartbeat"),
    )
}
