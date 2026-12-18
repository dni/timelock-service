//! End-to-end: the real HTTP server against a fake LNbits.

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use futures_util::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use timelock_service::crypto::{aes, certificate};
use timelock_service::{AppState, Settings, db, routes, service};

const XPRV: &str = "xprv9s21ZrQH143K3GJpoapnV8SFfukcVBSfeCficPSGfubmSFDxo1kuHnLisriDvSnRRuL2Qrg5ggqHKNVpxR86QEC8w35uxmGoggxtQTPvfUu";
const ADMIN: &str = "admin-key";
const HOOK: &str = "hook secret&x";
const NPUB: &str = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg";
const NPUB_HEX: &str = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e";

#[derive(Default)]
struct FakeLnbits {
    /// payment_hash → (preimage the invoice was made with, paid, preimage LNbits reports)
    invoices: HashMap<String, (String, bool, String)>,
    fail: bool,
    last_webhook: Option<String>,
}
type Fake = Arc<Mutex<FakeLnbits>>;

async fn fake_create(
    State(fake): State<Fake>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let mut f = fake.lock().unwrap();
    if f.fail {
        return Err(axum::http::StatusCode::BAD_GATEWAY);
    }
    let preimage = body["preimage"].as_str().unwrap().to_string();
    let hash = hex::encode(Sha256::digest(hex::decode(&preimage).unwrap()));
    f.last_webhook = body["webhook"].as_str().map(str::to_owned);
    f.invoices
        .insert(hash.clone(), (preimage.clone(), false, preimage));
    Ok(Json(
        json!({ "payment_hash": hash, "payment_request": format!("lnbc1fake{hash}") }),
    ))
}

async fn fake_check(State(fake): State<Fake>, Path(hash): Path<String>) -> Json<Value> {
    let f = fake.lock().unwrap();
    let (_, paid, reported) = f.invoices.get(&hash).cloned().unwrap_or_default();
    Json(json!({ "paid": paid, "preimage": null, "details": { "preimage": reported } }))
}

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("127.0.0.1:{}", addr.port())
}

struct Env {
    base: String,
    host: String,
    fake: Fake,
    state: AppState,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

async fn setup() -> Env {
    let fake: Fake = Arc::default();
    let lnbits = serve(
        Router::new()
            .route("/api/v1/payments", post(fake_create))
            .route("/api/v1/payments/{hash}", get(fake_check))
            .with_state(fake.clone()),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("data/timelock.db");
    let settings = Settings {
        bip46_xprv: XPRV.into(),
        bip46_xpub: None,
        lnbits_url: format!("http://{lnbits}/"),
        lnbits_invoice_key: "inv".into(),
        lnbits_webhook_secret: HOOK.into(),
        admin_api_key: ADMIN.into(),
        database_url: format!("sqlite+aiosqlite:///{}", db_path.display()),
        preimage_encryption_key: [9; 32],
        default_fee_rate: 0.1,
        invoice_expiry_seconds: 600,
        min_bond_sats: 0,
        service_base_url: "https://timelock.example.com/".into(),
        host: String::new(),
        port: 0,
        static_dir: dir.path().join("no-static"),
    };
    let pool = db::connect(&settings.sqlite_path().unwrap()).await.unwrap();
    let state = AppState::new(settings, pool);
    let host = serve(routes::router(state.clone())).await;
    Env {
        base: format!("http://{host}"),
        host,
        fake,
        state,
        http: reqwest::Client::new(),
        _dir: dir,
    }
}

impl Env {
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        admin: bool,
    ) -> (u16, Value) {
        let mut req = self
            .http
            .request(method.parse().unwrap(), format!("{}{path}", self.base));
        if admin {
            req = req.header("X-Admin-Key", ADMIN);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn funded_bond(&self, max_slots: i64) -> Value {
        let (s, bond) = self
            .call(
                "POST",
                "/api/v1/admin/bonds",
                Some(json!({"name": "Group", "max_slots": max_slots, "bond_sats": 1_000_000, "fee_rate": 0.08, "timelock_index": 0})),
                true,
            )
            .await;
        assert_eq!(s, 200, "{bond}");
        let id = bond["id"].as_str().unwrap();
        let (s, bond) = self
            .call(
                "POST",
                &format!("/api/v1/admin/bonds/{id}/record-utxo"),
                Some(json!({"txid": "ab".repeat(32), "vout": 1, "sats": 1_000_000})),
                true,
            )
            .await;
        assert_eq!(s, 200);
        bond
    }

    async fn order(&self, bond_id: &str) -> (u16, Value) {
        self.call(
            "POST",
            "/api/v1/bond/request",
            Some(json!({"bond_id": bond_id, "npub": NPUB})),
            false,
        )
        .await
    }

    fn set_paid(&self, hash: &str, reported_preimage: Option<String>) {
        let mut f = self.fake.lock().unwrap();
        let entry = f.invoices.get_mut(hash).unwrap();
        entry.1 = true;
        if let Some(p) = reported_preimage {
            entry.2 = p;
        }
    }

    fn preimage_of(&self, hash: &str) -> [u8; 32] {
        let f = self.fake.lock().unwrap();
        hex::decode(&f.invoices[hash].0)
            .unwrap()
            .try_into()
            .unwrap()
    }
}

#[tokio::test]
async fn admin_requires_key() {
    let env = setup().await;
    let (s, body) = env.call("GET", "/api/v1/admin/bonds", None, false).await;
    assert_eq!(s, 401);
    assert_eq!(body["detail"], "Invalid admin key");
    assert_eq!(
        env.call("GET", "/api/v1/admin/orders", None, true).await.0,
        200
    );
}

#[tokio::test]
async fn bond_creation_and_validation() {
    let env = setup().await;
    let (s, bond) = env
        .call(
            "POST",
            "/api/v1/admin/bonds",
            Some(
                json!({"name": "Solo", "max_slots": 1, "bond_sats": 500_000, "timelock_index": 0}),
            ),
            true,
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(bond["status"], "PENDING_FUNDING");
    assert_eq!(
        bond["timelocked_address"],
        "bc1qhhhf29f4nlyalyfrrpfrknxj9uwqk4qsyvkujsa7w0ulfur78xkspsqn84"
    );
    assert_eq!(bond["timelock_expiry"], 1_577_836_800);
    assert_eq!(bond["price_per_slot_sats"], 550_000);
    assert_eq!(bond["utxo"], Value::Null);
    assert_eq!(bond["fee_rate"], 0.1);

    // not on sale until funded
    assert_eq!(
        env.call("GET", "/api/v1/bonds", None, false).await.1,
        json!([])
    );
    let (s, err) = env.order(bond["id"].as_str().unwrap()).await;
    assert_eq!(
        (s, err["detail"].as_str().unwrap()),
        (400, "Bond is not available: PENDING_FUNDING")
    );

    let (s, by_months) = env
        .call("POST", "/api/v1/admin/bonds", Some(json!({"name": "Y", "max_slots": 1, "bond_sats": 1, "timelock_duration_months": 12})), true)
        .await;
    assert_eq!(s, 200);
    assert!(
        by_months["timelock_expiry"].as_i64().unwrap() > timelock_service::now() + 360 * 86_400
    );

    for (body, status) in [
        (json!({"name": "x", "max_slots": 1, "bond_sats": 1}), 400),
        (
            json!({"name": "x", "max_slots": 1, "bond_sats": 1, "timelock_index": 960}),
            400,
        ),
        (
            json!({"name": "x", "max_slots": 0, "bond_sats": 1, "timelock_index": 1}),
            400,
        ),
        (
            json!({"name": "x", "max_slots": 1, "bond_sats": 1, "timelock_index": 1, "fee_rate": -1}),
            422,
        ),
        (json!({"max_slots": 1}), 422),
    ] {
        let (s, err) = env
            .call("POST", "/api/v1/admin/bonds", Some(body.clone()), true)
            .await;
        assert_eq!(s, status, "{body} → {err}");
        assert!(err["detail"].is_string());
    }
    assert_eq!(
        env.call("GET", "/api/v1/admin/bonds/nope", None, true)
            .await
            .0,
        404
    );
    assert_eq!(
        env.call(
            "POST",
            "/api/v1/admin/bonds/nope/record-utxo",
            Some(json!({"txid": "a", "vout": 0})),
            true
        )
        .await
        .0,
        400
    );
}

#[tokio::test]
async fn order_pay_and_decrypt() {
    let env = setup().await;
    let bond = env.funded_bond(2).await;
    let bond_id = bond["id"].as_str().unwrap();
    assert_eq!(bond["status"], "AVAILABLE");
    assert_eq!(bond["utxo"], format!("{}:1", "ab".repeat(32)));

    let (_, list) = env.call("GET", "/api/v1/bonds", None, false).await;
    assert_eq!(list[0]["slots_available"], 2);
    assert_eq!(list[0]["price_per_slot_sats"], 540_000);

    let (s, order) = env.order(bond_id).await;
    assert_eq!(s, 200, "{order}");
    assert_eq!(order["state"], "PENDING_PAYMENT");
    assert_eq!(order["beneficiary_pubkey"], NPUB_HEX);
    assert_eq!(order["price_sats"], 540_000);
    assert_eq!(order["bond_sats"], 500_000);
    assert_eq!(order["bond_expiry"], 1_577_836_800);
    let hash = order["payment_hash"].as_str().unwrap().to_string();
    let order_id = order["order_id"].as_str().unwrap().to_string();
    assert_eq!(
        env.fake.lock().unwrap().last_webhook.as_deref(),
        Some("https://timelock.example.com/api/v1/webhook/payment?secret=hook+secret%26x")
    );

    // the payer decrypts the certificate with the invoice preimage
    let preimage = env.preimage_of(&hash);
    let cert_json = aes::decrypt_cert(
        order["encrypted_cert"].as_str().unwrap(),
        order["cert_nonce"].as_str().unwrap(),
        &preimage,
    )
    .unwrap();
    let cert: Value = serde_json::from_str(&cert_json).unwrap();
    assert!(cert_json.starts_with(r#"{"beneficiary_pubkey":""#));
    assert_eq!(cert["utxo"], format!("{}:1", "ab".repeat(32)));
    assert_eq!(cert["timelock_index"], 0);
    assert_eq!(cert["expiry"], 1_577_836_800);
    assert_eq!(
        cert["cert_sig"],
        certificate::sign_bond_cert(XPRV, 0, NPUB_HEX, 1_577_836_800).unwrap()
    );
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(cert["cert_sig"].as_str().unwrap())
            .unwrap()
            .len(),
        65
    );

    let (s, err) = env
        .call(
            "GET",
            &format!("/api/v1/bond/{order_id}/preimage"),
            None,
            false,
        )
        .await;
    assert_eq!(
        (s, err["detail"].as_str().unwrap()),
        (400, "Order is not paid")
    );

    // webhook auth
    let hook = |q: &str| format!("{}/api/v1/webhook/payment{q}", env.base);
    let r = env
        .http
        .post(hook(""))
        .json(&json!({"payment_hash": hash}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = env
        .http
        .post(hook("?secret=wrong"))
        .body(hash.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = env
        .http
        .post(hook(""))
        .header("X-Api-Key", HOOK)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.json::<Value>().await.unwrap(),
        json!({"ok": false, "error": "missing payment_hash"})
    );

    env.set_paid(&hash, None);
    let r = env
        .http
        .post(hook("?secret=hook%20secret%26x"))
        .json(&json!({"payment": {"checking_id": hash, "amount": 1}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.json::<Value>().await.unwrap(), json!({"ok": true}));

    let (_, status) = env
        .call("GET", &format!("/api/v1/bond/{order_id}"), None, false)
        .await;
    assert_eq!(status["state"], "PAID");
    let paid_at = status["paid_at"].as_i64().unwrap();
    assert_eq!(status["timelocked_address"], bond["timelocked_address"]);
    assert_eq!(status["encrypted_cert"], order["encrypted_cert"]);

    let (_, pre) = env
        .call(
            "GET",
            &format!("/api/v1/bond/{order_id}/preimage"),
            None,
            false,
        )
        .await;
    assert_eq!(pre["preimage"], hex::encode(preimage));

    // a repeated notification changes nothing
    service::handle_payment_confirmed(&env.state, &hash)
        .await
        .unwrap();
    let (_, again) = env
        .call("GET", &format!("/api/v1/bond/{order_id}"), None, false)
        .await;
    assert_eq!(again["paid_at"].as_i64().unwrap(), paid_at);

    let (_, orders) = env.call("GET", "/api/v1/admin/orders", None, true).await;
    assert_eq!(orders[0]["payment_hash"], hash.as_str());
    assert_eq!(orders[0]["state"], "PAID");
}

#[tokio::test]
async fn slots_fill_expire_and_lightning_down() {
    let env = setup().await;
    let bond = env.funded_bond(2).await;
    let bond_id = bond["id"].as_str().unwrap();

    let (_, first) = env.order(bond_id).await;
    let (s, _) = env.order(bond_id).await;
    assert_eq!(s, 200);
    let (_, b) = env
        .call("GET", &format!("/api/v1/admin/bonds/{bond_id}"), None, true)
        .await;
    assert_eq!(
        (
            b["status"].as_str().unwrap(),
            b["used_slots"].as_i64().unwrap()
        ),
        ("FULL", 2)
    );
    let (s, err) = env.order(bond_id).await;
    assert_eq!(
        (s, err["detail"].as_str().unwrap()),
        (400, "Bond is not available: FULL")
    );

    // the first order times out → its slot comes back
    sqlx::query("UPDATE bond_orders SET expires_at = 1 WHERE id = ?")
        .bind(first["order_id"].as_str().unwrap())
        .execute(&env.state.db)
        .await
        .unwrap();
    assert_eq!(service::expire_pending_orders(&env.state).await.unwrap(), 1);
    assert_eq!(service::expire_pending_orders(&env.state).await.unwrap(), 0);
    let (_, b) = env
        .call("GET", &format!("/api/v1/admin/bonds/{bond_id}"), None, true)
        .await;
    assert_eq!(
        (
            b["status"].as_str().unwrap(),
            b["used_slots"].as_i64().unwrap()
        ),
        ("AVAILABLE", 1)
    );
    let (_, o) = env
        .call(
            "GET",
            &format!("/api/v1/bond/{}", first["order_id"].as_str().unwrap()),
            None,
            false,
        )
        .await;
    assert_eq!(o["state"], "EXPIRED");

    // a payment for an expired order is ignored
    env.set_paid(first["payment_hash"].as_str().unwrap(), None);
    service::handle_payment_confirmed(&env.state, first["payment_hash"].as_str().unwrap())
        .await
        .unwrap();
    let (_, o) = env
        .call(
            "GET",
            &format!("/api/v1/bond/{}", first["order_id"].as_str().unwrap()),
            None,
            false,
        )
        .await;
    assert_eq!(o["state"], "EXPIRED");

    // LNbits down → 503 and the slot is not lost
    env.fake.lock().unwrap().fail = true;
    let (s, err) = env.order(bond_id).await;
    assert_eq!(
        (s, err["detail"].as_str().unwrap()),
        (503, "Lightning node not available")
    );
    let (_, b) = env
        .call("GET", &format!("/api/v1/admin/bonds/{bond_id}"), None, true)
        .await;
    assert_eq!(b["used_slots"], 1);

    let (s, err) = env
        .call(
            "POST",
            "/api/v1/bond/request",
            Some(json!({"bond_id": bond_id, "npub": "bad"})),
            false,
        )
        .await;
    assert_eq!(
        (s, err["detail"].as_str().unwrap()),
        (400, "Key has wrong length (expected 64 hex chars).")
    );
    assert_eq!(
        env.call("GET", "/api/v1/bond/nope", None, false).await.0,
        404
    );
}

#[tokio::test]
async fn refresh_rekeys_to_actual_preimage() {
    let env = setup().await;
    let bond = env.funded_bond(1).await;
    let (_, order) = env.order(bond["id"].as_str().unwrap()).await;
    let order_id = order["order_id"].as_str().unwrap();
    let hash = order["payment_hash"].as_str().unwrap();

    // still unpaid: refresh changes nothing
    let (_, r) = env
        .call(
            "POST",
            &format!("/api/v1/bond/{order_id}/refresh"),
            None,
            false,
        )
        .await;
    assert_eq!(r["state"], "PENDING_PAYMENT");

    // LNbits settled with a different preimage: the cert must follow it
    let actual = [0x42u8; 32];
    env.set_paid(hash, Some(hex::encode(actual)));
    let (_, r) = env
        .call(
            "POST",
            &format!("/api/v1/bond/{order_id}/refresh"),
            None,
            false,
        )
        .await;
    assert_eq!(r["state"], "PAID");
    assert_ne!(r["encrypted_cert"], order["encrypted_cert"]);
    let cert = aes::decrypt_cert(
        r["encrypted_cert"].as_str().unwrap(),
        r["cert_nonce"].as_str().unwrap(),
        &actual,
    )
    .unwrap();
    assert!(cert.contains(NPUB_HEX));
    let (_, pre) = env
        .call(
            "GET",
            &format!("/api/v1/bond/{order_id}/preimage"),
            None,
            false,
        )
        .await;
    assert_eq!(pre["preimage"], hex::encode(actual));
}

#[tokio::test]
async fn websocket_pushes_until_paid() {
    let env = setup().await;
    let bond = env.funded_bond(1).await;
    let (_, order) = env.order(bond["id"].as_str().unwrap()).await;
    let order_id = order["order_id"].as_str().unwrap();
    let hash = order["payment_hash"].as_str().unwrap();

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/api/v1/bond/{order_id}/ws", env.host))
            .await
            .unwrap();
    let first: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(first["state"], "PENDING_PAYMENT");

    env.set_paid(hash, None);
    service::handle_payment_confirmed(&env.state, hash)
        .await
        .unwrap();
    let paid: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(paid["state"], "PAID");
    assert!(ws.next().await.unwrap().unwrap().is_close());

    let (mut ws, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/api/v1/bond/missing/ws", env.host))
            .await
            .unwrap();
    let msg: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(msg, json!({"error": "Order not found"}));
}

#[tokio::test]
async fn health_and_routes() {
    let env = setup().await;
    assert_eq!(
        env.call("GET", "/health", None, false).await,
        (200, json!({"status": "ok"}))
    );
    let r = env
        .http
        .post(format!("{}/api/v1/bond/request", env.base))
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 422);
    assert!(r.json::<Value>().await.unwrap()["detail"].is_string());
    let r = env
        .http
        .get(format!("{}/api/v1/bonds", env.base))
        .header("Origin", "https://x.example")
        .send()
        .await
        .unwrap();
    assert!(r.headers().contains_key("access-control-allow-origin"));
}
