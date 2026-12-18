use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::AppState;
use crate::db::{self, Bond, bond_status};
use crate::error::ApiError;

#[derive(Serialize)]
struct BondListItem {
    id: String,
    name: String,
    description: String,
    max_slots: i64,
    slots_available: i64,
    bond_sats: i64,
    price_per_slot_sats: i64,
    fee_rate: f64,
    timelock_expiry: i64,
    status: String,
}

impl From<Bond> for BondListItem {
    fn from(b: Bond) -> Self {
        Self {
            slots_available: b.slots_available(),
            price_per_slot_sats: b.price_per_slot_sats(),
            id: b.id,
            name: b.name,
            description: b.description,
            max_slots: b.max_slots,
            bond_sats: b.bond_sats,
            fee_rate: b.fee_rate,
            timelock_expiry: b.timelock_expiry,
            status: b.status,
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new().route("/", get(list_available))
}

/// Bonds that are on sale.
async fn list_available(
    State(state): State<AppState>,
) -> Result<Json<Vec<BondListItem>>, ApiError> {
    let bonds = db::list_bonds(&state.db, Some(bond_status::AVAILABLE)).await?;
    Ok(Json(bonds.into_iter().map(Into::into).collect()))
}
