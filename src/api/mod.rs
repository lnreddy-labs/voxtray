pub mod routes;
pub mod stream;

use crate::engine::AppEngine;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

pub type SharedEngine = Arc<AppEngine>;

/// Build the complete Axum router exposing REST, WebSocket, SSE, Webhook, and MCP APIs.
pub fn build_router(engine: SharedEngine) -> Router {
    let cfg = engine.config_snapshot();
    let cors = build_cors(&cfg.server.allow_cors_origins);

    let protected = Router::new()
        .route("/api/v1/status", get(routes::status))
        .route("/api/v1/devices", get(routes::devices))
        // Recording lifecycle
        .route("/api/v1/recording/start", post(routes::start_recording))
        .route("/api/v1/recording/stop", post(routes::stop_recording))
        .route("/api/v1/recording/pause", post(routes::pause_recording))
        .route("/api/v1/recording/resume", post(routes::resume_recording))
        .route("/api/v1/recording/toggle", post(routes::toggle_recording))
        // Sessions & full transcripts
        .route("/api/v1/sessions", get(routes::list_sessions))
        .route("/api/v1/sessions/current", get(routes::current_session))
        .route(
            "/api/v1/sessions/{id}",
            get(routes::get_session)
                .patch(routes::update_session)
                .delete(routes::delete_session),
        )
        .route(
            "/api/v1/sessions/{id}/transcript",
            get(routes::get_session_transcript),
        )
        .route(
            "/api/v1/sessions/{id}/audio",
            get(routes::get_session_audio),
        )
        .route(
            "/api/v1/sessions/{id}/segments",
            post(routes::append_segment),
        )
        .route(
            "/api/v1/sessions/{id}/transcribe",
            post(routes::transcribe_into_session),
        )
        .route("/api/v1/transcribe", post(routes::transcribe_one_shot))
        // Search & recent transcript window
        .route("/api/v1/search", get(routes::search_transcripts))
        .route("/api/v1/context/recent", get(routes::recent_context))
        // Live streaming
        .route("/api/v1/stream/ws", get(stream::ws_handler))
        .route("/api/v1/stream/sse", get(stream::sse_handler))
        // Webhooks
        .route(
            "/api/v1/webhooks",
            get(routes::list_webhooks).post(routes::create_webhook),
        )
        .route("/api/v1/webhooks/{id}", delete(routes::delete_webhook))
        .route("/api/v1/webhooks/{id}/test", post(routes::test_webhook))
        .route(
            "/api/v1/webhooks/deliveries",
            get(routes::list_webhook_deliveries),
        )
        // Local config, language/hotwords & offline TinyASR packs
        .route("/api/v1/config", get(routes::get_config))
        .route("/api/v1/config/stt", patch(routes::configure_stt))
        .route("/api/v1/models", get(routes::list_models))
        .route("/api/v1/models/download", post(routes::download_model))
        // Native Streamable HTTP MCP endpoint (JSON-RPC 2.0)
        .route("/mcp", post(routes::mcp_http_handler))
        .layer(middleware::from_fn_with_state(
            engine.clone(),
            bearer_auth_middleware,
        ));

    Router::new()
        .route("/", get(routes::root_handler))
        .route("/ui", get(routes::viewer_ui))
        .route("/api/v1", get(routes::api_index))
        .route("/api/v1/health", get(routes::health))
        .merge(protected)
        .with_state(engine)
        .layer(cors)
        .layer(TraceLayer::new_for_http())
}

fn build_cors(origins: &[String]) -> CorsLayer {
    let base = CorsLayer::new()
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(Any);

    if origins.is_empty() || origins.iter().any(|o| o == "*") {
        base.allow_origin(Any)
    } else {
        let parsed: Vec<HeaderValue> = origins
            .iter()
            .filter_map(|o| HeaderValue::from_str(o).ok())
            .collect();
        base.allow_origin(parsed)
    }
}

/// Optional Bearer token check (`Authorization: Bearer <token>` or `?token=<token>` for WS/SSE).
async fn bearer_auth_middleware(
    State(engine): State<SharedEngine>,
    req: Request,
    next: Next,
) -> Response {
    let expected = engine.config_snapshot().server.auth_token;
    let Some(expected_token) = expected.filter(|t| !t.is_empty()) else {
        return next.run(req).await;
    };

    let header_ok = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|tok| tok == expected_token)
        .unwrap_or(false);

    let query_ok = req
        .uri()
        .query()
        .map(|q| {
            q.split('&')
                .filter_map(|pair| pair.split_once('='))
                .any(|(k, v)| k == "token" && v == expected_token)
        })
        .unwrap_or(false);

    if header_ok || query_ok {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "unauthorized: provide Authorization: Bearer <token> or ?token=<token>"
            })),
        )
            .into_response()
    }
}
