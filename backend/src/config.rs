use anyhow::{Context, Result, anyhow, bail};
use std::env;
use std::path::PathBuf;

/// Configuration, read from the environment (and `.env` in the working
/// directory, which never overrides variables that are already set).
#[derive(Clone, Debug)]
pub struct Settings {
    pub bip46_xprv: String,
    pub bip46_xpub: Option<String>,

    pub lnbits_url: String,
    pub lnbits_invoice_key: String,
    pub lnbits_webhook_secret: String,

    pub admin_api_key: String,

    pub database_url: String,
    /// 32-byte key that encrypts stored Lightning preimages at rest.
    pub preimage_encryption_key: [u8; 32],
    pub default_fee_rate: f64,
    pub invoice_expiry_seconds: i64,
    pub min_bond_sats: i64,
    pub service_base_url: String,

    pub host: String,
    pub port: u16,
    /// Built frontend served at `/` when the directory exists.
    pub static_dir: PathBuf,
}

fn required(name: &str) -> Result<String> {
    match env::var(name) {
        Ok(v) if !v.is_empty() => Ok(v),
        _ => bail!("missing required environment variable {name}"),
    }
}

fn optional(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

fn parsed<T: std::str::FromStr>(name: &str, default: T) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    match optional(name) {
        Some(v) => v.parse().map_err(|e| anyhow!("invalid {name}={v:?}: {e}")),
        None => Ok(default),
    }
}

impl Settings {
    pub fn from_env() -> Result<Self> {
        let _ = dotenvy::dotenv();

        let key_hex = required("PREIMAGE_ENCRYPTION_KEY")?;
        let key: [u8; 32] = hex::decode(key_hex.trim())
            .ok()
            .and_then(|b| b.try_into().ok())
            .context("PREIMAGE_ENCRYPTION_KEY must be 64 hex characters (32 bytes)")?;

        Ok(Self {
            bip46_xprv: required("BIP46_XPRV")?,
            bip46_xpub: optional("BIP46_XPUB"),
            lnbits_url: required("LNBITS_URL")?,
            lnbits_invoice_key: required("LNBITS_INVOICE_KEY")?,
            lnbits_webhook_secret: required("LNBITS_WEBHOOK_SECRET")?,
            admin_api_key: required("ADMIN_API_KEY")?,
            database_url: optional("DATABASE_URL")
                .unwrap_or_else(|| "sqlite:./data/timelock.db".into()),
            preimage_encryption_key: key,
            default_fee_rate: parsed("DEFAULT_FEE_RATE", 0.10)?,
            invoice_expiry_seconds: parsed("INVOICE_EXPIRY_SECONDS", 600)?,
            min_bond_sats: parsed("MIN_BOND_SATS", 100_000)?,
            service_base_url: optional("SERVICE_BASE_URL")
                .unwrap_or_else(|| "http://localhost:6011".into()),
            host: optional("HOST").unwrap_or_else(|| "0.0.0.0".into()),
            port: parsed("PORT", 8000)?,
            static_dir: optional("STATIC_DIR")
                .unwrap_or_else(|| "/app/static".into())
                .into(),
        })
    }

    /// Path of the SQLite file. Accepts the old SQLAlchemy form
    /// (`sqlite+aiosqlite:///./data/timelock.db`) as well as `sqlite:<path>`.
    pub fn sqlite_path(&self) -> Result<String> {
        let url = self.database_url.trim();
        for prefix in ["sqlite+aiosqlite:///", "sqlite:///", "sqlite://", "sqlite:"] {
            if let Some(path) = url.strip_prefix(prefix) {
                if path.is_empty() {
                    bail!("DATABASE_URL has no file path: {url}");
                }
                return Ok(path.to_string());
            }
        }
        bail!("only SQLite is supported, got DATABASE_URL={url}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_url(url: &str) -> Settings {
        Settings {
            bip46_xprv: String::new(),
            bip46_xpub: None,
            lnbits_url: String::new(),
            lnbits_invoice_key: String::new(),
            lnbits_webhook_secret: String::new(),
            admin_api_key: String::new(),
            database_url: url.into(),
            preimage_encryption_key: [0; 32],
            default_fee_rate: 0.1,
            invoice_expiry_seconds: 600,
            min_bond_sats: 0,
            service_base_url: String::new(),
            host: String::new(),
            port: 0,
            static_dir: PathBuf::new(),
        }
    }

    #[test]
    fn sqlite_path_accepts_sqlalchemy_urls() {
        assert_eq!(
            with_url("sqlite+aiosqlite:///./data/timelock.db")
                .sqlite_path()
                .unwrap(),
            "./data/timelock.db"
        );
        assert_eq!(
            with_url("sqlite+aiosqlite:////abs/t.db")
                .sqlite_path()
                .unwrap(),
            "/abs/t.db"
        );
        assert_eq!(with_url("sqlite:./x.db").sqlite_path().unwrap(), "./x.db");
        assert!(with_url("postgresql://x").sqlite_path().is_err());
    }
}
