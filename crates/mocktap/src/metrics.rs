use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::telemetry::TelemetryStore;

pub fn build_metrics_router(telemetry: Arc<TelemetryStore>) -> Router {
    Router::new()
        .route("/metrics", get(handle_metrics))
        .route("/healthz", get(handle_healthz))
        .with_state(telemetry)
}

async fn handle_metrics(State(telemetry): State<Arc<TelemetryStore>>) -> Response {
    let body = telemetry.render_prometheus_metrics();
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

async fn handle_healthz() -> Response {
    (StatusCode::OK, "ok\n").into_response()
}
