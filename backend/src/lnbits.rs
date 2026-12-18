//! LNbits REST client and payment-notification parsing.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct LnbitsClient {
    base: String,
    api_key: String,
    http: reqwest::Client,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Invoice {
    pub payment_hash: String,
    pub payment_request: String,
}

impl LnbitsClient {
    pub fn new(base_url: &str, invoice_key: &str) -> Self {
        Self {
            base: base_url.trim_end_matches('/').to_string(),
            api_key: invoice_key.to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("HTTP client"),
        }
    }

    /// Creates an incoming invoice whose payment hash is `sha256(preimage)`.
    pub async fn create_invoice(
        &self,
        amount_sats: i64,
        memo: &str,
        preimage_hex: &str,
        expiry_seconds: i64,
        webhook_url: &str,
    ) -> Result<Invoice> {
        let body = json!({
            "out": false,
            "amount": amount_sats,
            "memo": memo,
            "expiry": expiry_seconds,
            "webhook": webhook_url,
            "preimage": preimage_hex,
        });
        let resp = self
            .http
            .post(format!("{}/api/v1/payments", self.base))
            .header("X-Api-Key", &self.api_key)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        resp.json()
            .await
            .context("unexpected LNbits invoice response")
    }

    /// The full payment record (`paid`, `preimage`, `details`, ...).
    pub async fn check_invoice(&self, payment_hash: &str) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}/api/v1/payments/{payment_hash}", self.base))
            .header("X-Api-Key", &self.api_key)
            .send()
            .await?
            .error_for_status()?;
        Ok(resp.json().await?)
    }

    pub async fn get_wallet(&self) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}/api/v1/wallet", self.base))
            .header("X-Api-Key", &self.api_key)
            .send()
            .await?
            .error_for_status()?;
        Ok(resp.json().await?)
    }

    /// `ws(s)://<lnbits>/api/v1/ws/<wallet_id>`: pushes the wallet's payments.
    pub async fn wallet_websocket_url(&self) -> Result<String> {
        let wallet = self.get_wallet().await?;
        let Some(wallet_id) = wallet.get("id").and_then(Value::as_str) else {
            bail!("LNbits wallet response has no id");
        };
        websocket_url(&self.base, wallet_id)
    }
}

fn websocket_url(base: &str, wallet_id: &str) -> Result<String> {
    let url = url::Url::parse(base).context("invalid LNBITS_URL")?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    let host = url.host_str().context("LNBITS_URL has no host")?;
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = url.path().trim_end_matches('/');
    Ok(format!(
        "{scheme}://{host}{port}{path}/api/v1/ws/{wallet_id}"
    ))
}

/// Finds the payment hash in an LNbits webhook body or websocket message:
/// JSON with `payment_hash` / `checking_id` / `hash`, possibly nested under
/// `payment` / `data` / `wallet_payment`, or just the bare hash as text.
pub fn extract_payment_hash_str(raw: &str) -> Option<String> {
    let stripped = raw.trim();
    if stripped.is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(stripped) {
        Ok(value) => extract_payment_hash(&value),
        Err(_) => Some(stripped.trim_matches('"').to_string()).filter(|s| !s.is_empty()),
    }
}

pub fn extract_payment_hash(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => extract_payment_hash_str(s),
        Value::Object(map) => {
            for key in ["payment_hash", "checking_id", "hash"] {
                match map.get(key) {
                    Some(Value::String(s)) if !s.is_empty() => return Some(s.clone()),
                    Some(Value::Number(n)) => return Some(n.to_string()),
                    _ => {}
                }
            }
            ["payment", "data", "wallet_payment"]
                .into_iter()
                .filter_map(|key| map.get(key))
                .filter(|v| v.is_object() || v.is_string())
                .find_map(extract_payment_hash)
        }
        _ => None,
    }
}

/// The 32-byte preimage from a paid LNbits payment record, if present and valid.
pub fn invoice_preimage(invoice: &Value) -> Option<[u8; 32]> {
    let candidate = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let preimage = candidate(invoice.get("preimage"))
        .or_else(|| candidate(invoice.get("details").and_then(|d| d.get("preimage"))))?;
    hex::decode(preimage).ok()?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payment_hash_shapes() {
        assert_eq!(
            extract_payment_hash_str(r#"{"payment_hash":"abc"}"#).as_deref(),
            Some("abc")
        );
        assert_eq!(
            extract_payment_hash_str(r#"{"checking_id":"def"}"#).as_deref(),
            Some("def")
        );
        assert_eq!(
            extract_payment_hash_str(r#"{"payment":{"hash":"x1"}}"#).as_deref(),
            Some("x1")
        );
        assert_eq!(
            extract_payment_hash_str(r#"{"wallet_balance":5,"payment":{"payment_hash":"p"}}"#)
                .as_deref(),
            Some("p")
        );
        assert_eq!(
            extract_payment_hash_str(r#"{"data":"{\"payment_hash\":\"n\"}"}"#).as_deref(),
            Some("n")
        );
        assert_eq!(
            extract_payment_hash_str("  rawhash \n").as_deref(),
            Some("rawhash")
        );
        assert_eq!(
            extract_payment_hash_str(r#""quoted""#).as_deref(),
            Some("quoted")
        );
        assert_eq!(extract_payment_hash_str(r#"{"payment_hash":""}"#), None);
        assert_eq!(extract_payment_hash_str(r#"{"other":1}"#), None);
        assert_eq!(extract_payment_hash_str("[1,2]"), None);
        assert_eq!(extract_payment_hash_str(""), None);
    }

    #[test]
    fn ws_url() {
        assert_eq!(
            websocket_url("https://ln.example.com", "w1").unwrap(),
            "wss://ln.example.com/api/v1/ws/w1"
        );
        assert_eq!(
            websocket_url("http://localhost:5000/", "w").unwrap(),
            "ws://localhost:5000/api/v1/ws/w"
        );
        assert_eq!(
            websocket_url("https://h/lnbits/", "w").unwrap(),
            "wss://h/lnbits/api/v1/ws/w"
        );
    }

    #[test]
    fn preimage() {
        let p = "11".repeat(32);
        assert_eq!(invoice_preimage(&json!({"preimage": p})), Some([0x11; 32]));
        assert_eq!(
            invoice_preimage(&json!({"preimage": null, "details": {"preimage": p}})),
            Some([0x11; 32])
        );
        assert_eq!(invoice_preimage(&json!({"preimage": "zz"})), None);
        assert_eq!(invoice_preimage(&json!({"preimage": "1111"})), None);
        assert_eq!(invoice_preimage(&json!({})), None);
    }
}
