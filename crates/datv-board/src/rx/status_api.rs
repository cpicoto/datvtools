// SPDX-License-Identifier: GPL-3.0-or-later
//! Localhost status endpoint of the `datv-sdr-rx` sidecar (see the crate README for the contract).

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::sync::{mpsc, watch};

use super::RxStatus;

#[derive(Clone)]
struct ApiState {
    status: watch::Receiver<RxStatus>,
    shutdown: Option<mpsc::Sender<()>>,
}

/// `GET /status`, `GET /health` and, when `shutdown` is given, `POST /shutdown`.
pub fn router(status: watch::Receiver<RxStatus>, shutdown: Option<mpsc::Sender<()>>) -> Router {
    Router::new()
        .route("/status", get(get_status))
        .route("/health", get(get_health))
        .route("/shutdown", post(post_shutdown))
        .with_state(ApiState { status, shutdown })
}

async fn get_status(State(s): State<ApiState>) -> Json<RxStatus> {
    Json(s.status.borrow().clone())
}

async fn get_health(State(s): State<ApiState>) -> impl IntoResponse {
    let st = s.status.borrow();
    let code = if st.running {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        code,
        Json(json!({
            "ok": st.running,
            "board_id": st.board_id,
            "connected": st.connected,
            "locked": st.ts.locked,
        })),
    )
}

async fn post_shutdown(State(s): State<ApiState>) -> impl IntoResponse {
    match s.shutdown {
        Some(tx) => {
            let _ = tx.try_send(());
            (StatusCode::ACCEPTED, Json(json!({ "ok": true })))
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "shutdown is not enabled" })),
        ),
    }
}
