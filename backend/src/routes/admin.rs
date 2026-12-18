use axum::extract::{Path, Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::{ApiJson, secret_eq};
use crate::AppState;
use crate::db::{self, Bond};
use crate::error::ApiError;
use crate::service::{self, NewBond};

#[derive(Deserialize)]
struct CreateBondBody {
    name: String,
    #[serde(default)]
    description: String,
    max_slots: i64,
    bond_sats: i64,
    fee_rate: Option<f64>,
    /// BIP46 index (0–959); auto-selected from timelock_duration_months when omitted.
    timelock_index: Option<i64>,
    timelock_duration_months: Option<i64>,
}

#[derive(Deserialize)]
struct RecordUtxoBody {
    txid: String,
    vout: i64,
    sats: Option<i64>,
}

#[derive(Serialize)]
struct AdminBondResponse {
    id: String,
    name: String,
    description: String,
    max_slots: i64,
    used_slots: i64,
    bond_sats: i64,
    price_per_slot_sats: i64,
    fee_rate: f64,
    timelock_index: i64,
    timelock_expiry: i64,
    timelocked_address: String,
    utxo: Option<String>,
    utxo_sats: Option<i64>,
    status: String,
    confirmed_at: Option<i64>,
    created_at: i64,
}

impl From<Bond> for AdminBondResponse {
    fn from(b: Bond) -> Self {
        Self {
            price_per_slot_sats: b.price_per_slot_sats(),
            utxo: b.utxo(),
            id: b.id,
            name: b.name,
            description: b.description,
            max_slots: b.max_slots,
            used_slots: b.used_slots,
            bond_sats: b.bond_sats,
            fee_rate: b.fee_rate,
            timelock_index: b.timelock_index,
            timelock_expiry: b.timelock_expiry,
            timelocked_address: b.timelocked_address,
            utxo_sats: b.utxo_sats,
            status: b.status,
            confirmed_at: b.confirmed_at,
            created_at: b.created_at,
        }
    }
}

#[derive(Serialize)]
struct AdminOrder {
    id: String,
    state: String,
    bond_id: String,
    beneficiary_npub: String,
    price_sats: i64,
    bond_sats: i64,
    payment_hash: String,
    created_at: i64,
    paid_at: Option<i64>,
    expires_at: i64,
}

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/bonds", post(create_bond).get(list_bonds))
        .route("/bonds/{bond_id}", get(get_bond))
        .route("/bonds/{bond_id}/record-utxo", post(record_utxo))
        .route("/orders", get(list_orders))
        .route_layer(middleware::from_fn_with_state(state, require_admin))
}

async fn require_admin(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let key = req
        .headers()
        .get("x-admin-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !secret_eq(key, &state.settings.admin_api_key) {
        return Err(ApiError::new(
            axum::http::StatusCode::UNAUTHORIZED,
            "Invalid admin key",
        ));
    }
    Ok(next.run(req).await)
}

async fn create_bond(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<CreateBondBody>,
) -> Result<Json<AdminBondResponse>, ApiError> {
    let fee_rate = body.fee_rate.unwrap_or(state.settings.default_fee_rate);
    if !(fee_rate >= 0.0 && fee_rate.is_finite()) {
        return Err(ApiError::unprocessable(
            "fee_rate must be greater than or equal to 0",
        ));
    }
    let bond = service::create_bond(
        &state,
        NewBond {
            name: body.name,
            description: body.description,
            max_slots: body.max_slots,
            bond_sats: body.bond_sats,
            fee_rate,
            timelock_index: body.timelock_index,
            timelock_duration_months: body.timelock_duration_months,
        },
    )
    .await?;
    Ok(Json(bond.into()))
}

async fn list_bonds(
    State(state): State<AppState>,
) -> Result<Json<Vec<AdminBondResponse>>, ApiError> {
    Ok(Json(
        db::list_bonds(&state.db, None)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn get_bond(
    State(state): State<AppState>,
    Path(bond_id): Path<String>,
) -> Result<Json<AdminBondResponse>, ApiError> {
    let bond = db::get_bond(&state.db, &bond_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Bond not found"))?;
    Ok(Json(bond.into()))
}

async fn record_utxo(
    State(state): State<AppState>,
    Path(bond_id): Path<String>,
    ApiJson(body): ApiJson<RecordUtxoBody>,
) -> Result<Json<AdminBondResponse>, ApiError> {
    let bond =
        service::record_bond_utxo(&state, &bond_id, &body.txid, body.vout, body.sats).await?;
    Ok(Json(bond.into()))
}

async fn list_orders(State(state): State<AppState>) -> Result<Json<Vec<AdminOrder>>, ApiError> {
    let orders = db::list_orders(&state.db).await?;
    Ok(Json(
        orders
            .into_iter()
            .map(|o| AdminOrder {
                id: o.id,
                state: o.state,
                bond_id: o.bond_id,
                beneficiary_npub: o.beneficiary_npub,
                price_sats: o.price_sats,
                bond_sats: o.bond_sats,
                payment_hash: o.lnbits_payment_hash,
                created_at: o.created_at,
                paid_at: o.paid_at,
                expires_at: o.expires_at,
            })
            .collect(),
    ))
}
