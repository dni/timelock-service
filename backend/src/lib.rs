//! NIP-600 fidelity bond certificate service.

pub mod config;
pub mod crypto;
pub mod db;
pub mod error;
pub mod jobs;
pub mod lnbits;
pub mod routes;
pub mod service;

use std::sync::Arc;

pub use config::Settings;

/// Shared application state handed to every request handler and job.
#[derive(Clone)]
pub struct AppState {
    pub settings: Arc<Settings>,
    pub db: sqlx::SqlitePool,
    pub lnbits: lnbits::LnbitsClient,
}

impl AppState {
    pub fn new(settings: Settings, db: sqlx::SqlitePool) -> Self {
        let lnbits = lnbits::LnbitsClient::new(&settings.lnbits_url, &settings.lnbits_invoice_key);
        Self {
            settings: Arc::new(settings),
            db,
            lnbits,
        }
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
