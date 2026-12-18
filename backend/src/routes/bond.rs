use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

use super::ApiJson;
use crate::db::{self, Bond, Order, order_state};
use crate::error::ApiError;
use crate::{AppState, service};

#[derive(Deserialize)]
struct BondRequestBody {
    bond_id: String,
    /// Nostr pubkey: 64 hex chars or npub1… bech32.
    npub: String,
}

#[derive(Serialize)]
struct BondOrderResponse {
    order_id: String,
    state: String,
    beneficiary_pubkey: String,
    invoice: String,
    payment_hash: String,
    price_sats: i64,
    bond_sats: i64,
    encrypted_cert: Option<String>,
    cert_nonce: Option<String>,
    timelocked_address: String,
    bond_expiry: i64,
    expires_at: i64,
}

#[derive(Serialize, Clone, PartialEq)]
struct BondStatusResponse {
    order_id: String,
    state: String,
    beneficiary_pubkey: String,
    invoice: String,
    price_sats: i64,
    bond_sats: i64,
    encrypted_cert: Option<String>,
    cert_nonce: Option<String>,
    payment_hash: String,
    timelocked_address: String,
    bond_expiry: i64,
    expires_at: i64,
    paid_at: Option<i64>,
}

fn status_response(order: Order, bond: Option<&Bond>) -> BondStatusResponse {
    BondStatusResponse {
        order_id: order.id,
        state: order.state,
        beneficiary_pubkey: order.beneficiary_npub,
        invoice: order.payment_request,
        price_sats: order.price_sats,
        bond_sats: order.bond_sats,
        encrypted_cert: order.encrypted_cert,
        cert_nonce: order.cert_nonce,
        payment_hash: order.lnbits_payment_hash,
        timelocked_address: bond
            .map(|b| b.timelocked_address.clone())
            .unwrap_or_default(),
        bond_expiry: bond.map(|b| b.timelock_expiry).unwrap_or(0),
        expires_at: order.expires_at,
        paid_at: order.paid_at,
    }
}

async fn load_status(
    state: &AppState,
    order_id: &str,
) -> Result<Option<BondStatusResponse>, ApiError> {
    let Some(order) = db::get_order(&state.db, order_id).await? else {
        return Ok(None);
    };
    let bond = db::get_bond(&state.db, &order.bond_id).await?;
    Ok(Some(status_response(order, bond.as_ref())))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/request", post(request_bond))
        .route("/{order_id}", get(get_status))
        .route("/{order_id}/refresh", post(refresh_status))
        .route("/{order_id}/preimage", get(get_preimage))
        .route("/{order_id}/ws", get(watch_status))
}

async fn request_bond(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<BondRequestBody>,
) -> Result<Json<BondOrderResponse>, ApiError> {
    let (order, bond) = service::create_order(&state, &body.bond_id, &body.npub).await?;
    Ok(Json(BondOrderResponse {
        order_id: order.id,
        state: order.state,
        beneficiary_pubkey: order.beneficiary_npub,
        invoice: order.payment_request,
        payment_hash: order.lnbits_payment_hash,
        price_sats: order.price_sats,
        bond_sats: order.bond_sats,
        encrypted_cert: order.encrypted_cert,
        cert_nonce: order.cert_nonce,
        timelocked_address: bond.timelocked_address,
        bond_expiry: bond.timelock_expiry,
        expires_at: order.expires_at,
    }))
}

async fn get_status(
    State(state): State<AppState>,
    Path(order_id): Path<String>,
) -> Result<Json<BondStatusResponse>, ApiError> {
    load_status(&state, &order_id)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::not_found("Order not found"))
}

/// Asks LNbits directly whether the invoice is paid (manual refresh).
async fn refresh_status(
    State(state): State<AppState>,
    Path(order_id): Path<String>,
) -> Result<Json<BondStatusResponse>, ApiError> {
    let order = db::get_order(&state.db, &order_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Order not found"))?;
    if order.state == order_state::PENDING_PAYMENT && !order.lnbits_payment_hash.is_empty() {
        match state.lnbits.check_invoice(&order.lnbits_payment_hash).await {
            Ok(invoice)
                if invoice
                    .get("paid")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false) =>
            {
                if let Err(e) =
                    service::handle_payment_confirmed(&state, &order.lnbits_payment_hash).await
                {
                    tracing::warn!("Confirming order {order_id} after manual check failed: {e:?}");
                }
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("LNbits manual check failed for order {order_id}: {e:#}"),
        }
    }
    get_status(State(state), Path(order_id)).await
}

async fn get_preimage(
    State(state): State<AppState>,
    Path(order_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let preimage = service::paid_order_preimage(&state, &order_id).await?;
    Ok(Json(json!({ "preimage": preimage })))
}

/// Pushes the order status whenever it changes; closes once PAID or EXPIRED.
async fn watch_status(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Path(order_id): Path<String>,
) -> Response {
    ws.on_upgrade(move |socket| watch_loop(socket, state, order_id))
}

async fn close(socket: &mut WebSocket, code: u16) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        })))
        .await;
}

async fn watch_loop(mut socket: WebSocket, state: AppState, order_id: String) {
    let mut last: Option<(String, Option<i64>)> = None;
    loop {
        let status = match load_status(&state, &order_id).await {
            Ok(Some(status)) => status,
            Ok(None) => {
                let _ = socket
                    .send(Message::Text(
                        json!({ "error": "Order not found" }).to_string().into(),
                    ))
                    .await;
                close(&mut socket, 1008).await;
                return;
            }
            Err(_) => {
                close(&mut socket, 1011).await;
                return;
            }
        };

        let current = (status.state.clone(), status.paid_at);
        if last.as_ref() != Some(&current) {
            let text = serde_json::to_string(&status).unwrap_or_default();
            if socket.send(Message::Text(text.into())).await.is_err() {
                return;
            }
            last = Some(current);
        }
        if status.state == order_state::PAID || status.state == order_state::EXPIRED {
            close(&mut socket, 1000).await;
            return;
        }

        // wait a second, but notice a client that went away
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            msg = socket.recv() => match msg {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                Some(Ok(_)) => {}
            },
        }
    }
}
