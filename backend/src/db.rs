//! SQLite storage. The schema is the one the Python service created, so an
//! existing `timelock.db` is used as-is.

use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

pub mod bond_status {
    pub const PENDING_FUNDING: &str = "PENDING_FUNDING";
    pub const AVAILABLE: &str = "AVAILABLE";
    pub const FULL: &str = "FULL";
    pub const EXPIRED: &str = "EXPIRED";
}

pub mod order_state {
    pub const PENDING_PAYMENT: &str = "PENDING_PAYMENT";
    pub const PAID: &str = "PAID";
    pub const EXPIRED: &str = "EXPIRED";
}

const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS bonds (
        id VARCHAR NOT NULL,
        name VARCHAR NOT NULL,
        description VARCHAR NOT NULL,
        max_slots INTEGER NOT NULL,
        bond_sats INTEGER NOT NULL,
        fee_rate FLOAT NOT NULL,
        timelock_index INTEGER NOT NULL,
        timelock_expiry INTEGER NOT NULL,
        timelocked_address VARCHAR NOT NULL,
        bond_pubkey_hex VARCHAR NOT NULL,
        witness_script_hex VARCHAR NOT NULL,
        utxo_txid VARCHAR,
        utxo_vout INTEGER,
        utxo_sats INTEGER,
        status VARCHAR NOT NULL,
        used_slots INTEGER NOT NULL,
        confirmed_at INTEGER,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (id)
    )",
    "CREATE TABLE IF NOT EXISTS bond_orders (
        id VARCHAR NOT NULL,
        bond_id VARCHAR NOT NULL,
        beneficiary_npub VARCHAR NOT NULL,
        bond_sats INTEGER NOT NULL,
        price_sats INTEGER NOT NULL,
        state VARCHAR NOT NULL,
        preimage_hash VARCHAR NOT NULL,
        preimage_r_enc VARCHAR NOT NULL,
        payment_request VARCHAR NOT NULL,
        encrypted_cert VARCHAR,
        cert_nonce VARCHAR,
        lnbits_payment_hash VARCHAR NOT NULL,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        paid_at INTEGER,
        PRIMARY KEY (id),
        FOREIGN KEY(bond_id) REFERENCES bonds (id)
    )",
    "CREATE INDEX IF NOT EXISTS ix_bond_orders_lnbits_payment_hash ON bond_orders (lnbits_payment_hash)",
];

/// Opens (creating if needed) the database file and its tables.
pub async fn connect(path: &str) -> Result<SqlitePool> {
    if let Some(dir) = Path::new(path)
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
    {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let options = SqliteConnectOptions::from_str(&format!("sqlite:{path}"))?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;
    for stmt in SCHEMA {
        sqlx::query(stmt).execute(&pool).await?;
    }
    Ok(pool)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Bond {
    pub id: String,
    pub name: String,
    pub description: String,
    pub max_slots: i64,
    pub bond_sats: i64,
    pub fee_rate: f64,
    pub timelock_index: i64,
    pub timelock_expiry: i64,
    pub timelocked_address: String,
    pub bond_pubkey_hex: String,
    pub witness_script_hex: String,
    pub utxo_txid: Option<String>,
    pub utxo_vout: Option<i64>,
    pub utxo_sats: Option<i64>,
    pub status: String,
    pub used_slots: i64,
    pub confirmed_at: Option<i64>,
    pub created_at: i64,
}

impl Bond {
    /// `ceil(bond_sats / max_slots × (1 + fee_rate))`, in the same float
    /// arithmetic as before so prices don't shift by a sat.
    pub fn price_per_slot_sats(&self) -> i64 {
        if self.max_slots <= 0 {
            return 0;
        }
        ((self.bond_sats as f64 / self.max_slots as f64) * (1.0 + self.fee_rate)).ceil() as i64
    }

    pub fn utxo(&self) -> Option<String> {
        match (&self.utxo_txid, self.utxo_vout) {
            (Some(txid), Some(vout)) => Some(format!("{txid}:{vout}")),
            _ => None,
        }
    }

    pub fn slots_available(&self) -> i64 {
        if self.status != bond_status::AVAILABLE {
            return 0;
        }
        (self.max_slots - self.used_slots).max(0)
    }
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct Order {
    pub id: String,
    pub bond_id: String,
    pub beneficiary_npub: String,
    pub bond_sats: i64,
    pub price_sats: i64,
    pub state: String,
    pub preimage_hash: String,
    pub preimage_r_enc: String,
    pub payment_request: String,
    pub encrypted_cert: Option<String>,
    pub cert_nonce: Option<String>,
    pub lnbits_payment_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub paid_at: Option<i64>,
}

// ── bonds ────────────────────────────────────────────────────────────────────

pub async fn insert_bond(pool: &SqlitePool, b: &Bond) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO bonds (id, name, description, max_slots, bond_sats, fee_rate, timelock_index,
            timelock_expiry, timelocked_address, bond_pubkey_hex, witness_script_hex, utxo_txid,
            utxo_vout, utxo_sats, status, used_slots, confirmed_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&b.id)
    .bind(&b.name)
    .bind(&b.description)
    .bind(b.max_slots)
    .bind(b.bond_sats)
    .bind(b.fee_rate)
    .bind(b.timelock_index)
    .bind(b.timelock_expiry)
    .bind(&b.timelocked_address)
    .bind(&b.bond_pubkey_hex)
    .bind(&b.witness_script_hex)
    .bind(&b.utxo_txid)
    .bind(b.utxo_vout)
    .bind(b.utxo_sats)
    .bind(&b.status)
    .bind(b.used_slots)
    .bind(b.confirmed_at)
    .bind(b.created_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_bond(pool: &SqlitePool, id: &str) -> sqlx::Result<Option<Bond>> {
    sqlx::query_as("SELECT * FROM bonds WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn list_bonds(pool: &SqlitePool, status: Option<&str>) -> sqlx::Result<Vec<Bond>> {
    match status {
        Some(s) => {
            sqlx::query_as("SELECT * FROM bonds WHERE status = ?")
                .bind(s)
                .fetch_all(pool)
                .await
        }
        None => sqlx::query_as("SELECT * FROM bonds").fetch_all(pool).await,
    }
}

pub async fn record_bond_utxo(
    pool: &SqlitePool,
    id: &str,
    txid: &str,
    vout: i64,
    sats: Option<i64>,
    now: i64,
) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE bonds SET utxo_txid = ?, utxo_vout = ?, utxo_sats = COALESCE(?, utxo_sats),
            status = ?, confirmed_at = ? WHERE id = ?",
    )
    .bind(txid)
    .bind(vout)
    .bind(sats)
    .bind(bond_status::AVAILABLE)
    .bind(now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Atomically takes one slot of an AVAILABLE bond; marks it FULL when that was
/// the last one. Returns false when no slot was free.
pub async fn reserve_slot(pool: &SqlitePool, bond_id: &str) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE bonds SET used_slots = used_slots + 1,
            status = CASE WHEN used_slots + 1 >= max_slots THEN ? ELSE status END
         WHERE id = ? AND status = ? AND used_slots < max_slots",
    )
    .bind(bond_status::FULL)
    .bind(bond_id)
    .bind(bond_status::AVAILABLE)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() == 1)
}

/// Gives a slot back; a FULL bond becomes AVAILABLE again.
pub async fn release_slot(pool: &SqlitePool, bond_id: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE bonds SET used_slots = used_slots - 1,
            status = CASE WHEN status = ? THEN ? ELSE status END
         WHERE id = ? AND used_slots > 0",
    )
    .bind(bond_status::FULL)
    .bind(bond_status::AVAILABLE)
    .bind(bond_id)
    .execute(pool)
    .await?;
    Ok(())
}

// ── orders ───────────────────────────────────────────────────────────────────

pub async fn insert_order(pool: &SqlitePool, o: &Order) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO bond_orders (id, bond_id, beneficiary_npub, bond_sats, price_sats, state,
            preimage_hash, preimage_r_enc, payment_request, encrypted_cert, cert_nonce,
            lnbits_payment_hash, created_at, expires_at, paid_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&o.id)
    .bind(&o.bond_id)
    .bind(&o.beneficiary_npub)
    .bind(o.bond_sats)
    .bind(o.price_sats)
    .bind(&o.state)
    .bind(&o.preimage_hash)
    .bind(&o.preimage_r_enc)
    .bind(&o.payment_request)
    .bind(&o.encrypted_cert)
    .bind(&o.cert_nonce)
    .bind(&o.lnbits_payment_hash)
    .bind(o.created_at)
    .bind(o.expires_at)
    .bind(o.paid_at)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_order(pool: &SqlitePool, id: &str) -> sqlx::Result<Option<Order>> {
    sqlx::query_as("SELECT * FROM bond_orders WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn get_order_by_payment_hash(
    pool: &SqlitePool,
    hash: &str,
) -> sqlx::Result<Option<Order>> {
    sqlx::query_as("SELECT * FROM bond_orders WHERE lnbits_payment_hash = ?")
        .bind(hash)
        .fetch_optional(pool)
        .await
}

pub async fn list_orders(pool: &SqlitePool) -> sqlx::Result<Vec<Order>> {
    sqlx::query_as("SELECT * FROM bond_orders")
        .fetch_all(pool)
        .await
}

pub async fn expired_pending_orders(pool: &SqlitePool, now: i64) -> sqlx::Result<Vec<Order>> {
    sqlx::query_as("SELECT * FROM bond_orders WHERE state = ? AND expires_at < ?")
        .bind(order_state::PENDING_PAYMENT)
        .bind(now)
        .fetch_all(pool)
        .await
}

/// PENDING_PAYMENT → EXPIRED. False when the order already left that state
/// (e.g. it got paid meanwhile), so the slot is returned exactly once.
pub async fn expire_order(pool: &SqlitePool, id: &str) -> sqlx::Result<bool> {
    let res = sqlx::query("UPDATE bond_orders SET state = ? WHERE id = ? AND state = ?")
        .bind(order_state::EXPIRED)
        .bind(id)
        .bind(order_state::PENDING_PAYMENT)
        .execute(pool)
        .await?;
    Ok(res.rows_affected() == 1)
}

/// Marks an order PAID, optionally re-keying its certificate to the preimage
/// the payer actually received.
pub async fn mark_order_paid(
    pool: &SqlitePool,
    id: &str,
    paid_at: i64,
    rekey: Option<(&str, &str, &str, &str)>, // (encrypted_cert, cert_nonce, preimage_hash, preimage_r_enc)
) -> sqlx::Result<()> {
    match rekey {
        None => {
            sqlx::query("UPDATE bond_orders SET state = ?, paid_at = ? WHERE id = ?")
                .bind(order_state::PAID)
                .bind(paid_at)
                .bind(id)
                .execute(pool)
                .await?;
        }
        Some((cert, nonce, hash, enc)) => {
            sqlx::query(
                "UPDATE bond_orders SET state = ?, paid_at = ?, encrypted_cert = ?, cert_nonce = ?,
                    preimage_hash = ?, preimage_r_enc = ? WHERE id = ?",
            )
            .bind(order_state::PAID)
            .bind(paid_at)
            .bind(cert)
            .bind(nonce)
            .bind(hash)
            .bind(enc)
            .bind(id)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}
