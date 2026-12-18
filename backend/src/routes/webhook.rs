use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;
use std::collections::HashMap;

use super::secret_eq;
use crate::lnbits::extract_payment_hash_str;
use crate::{AppState, service};

pub fn router() -> Router<AppState> {
    Router::new().route("/payment", post(payment_webhook))
}

/// LNbits payment webhook. LNbits doesn't reliably send custom headers, so the
/// secret is accepted as `X-Api-Key` or as the `secret` query parameter.
async fn payment_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: String,
) -> Response {
    let secret = &state.settings.lnbits_webhook_secret;
    let header_key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let query_key = query.get("secret").map(String::as_str).unwrap_or("");
    if !(secret_eq(header_key, secret) || secret_eq(query_key, secret)) {
        tracing::warn!("Payment webhook: invalid API key");
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let Some(payment_hash) = extract_payment_hash_str(&body) else {
        tracing::warn!("Payment webhook: missing payment_hash in {body:?}");
        return Json(json!({ "ok": false, "error": "missing payment_hash" })).into_response();
    };
    tracing::info!("Payment webhook received: payment_hash={payment_hash}");

    match service::handle_payment_confirmed(&state, &payment_hash).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => crate::error::ApiError::from(e).into_response(),
    }
}
