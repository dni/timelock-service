//! Background jobs: order expiry, and LNbits payment notifications.

use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

use crate::lnbits::extract_payment_hash_str;
use crate::{AppState, service};

/// Expires unpaid orders past their deadline and returns their slots.
pub async fn order_expiry(state: AppState, interval: Duration) {
    loop {
        match service::expire_pending_orders(&state).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("Expiry job: expired {n} order(s)"),
            Err(e) => tracing::error!("Order expiry job error: {e:?}"),
        }
        tokio::time::sleep(interval).await;
    }
}

/// Follows the LNbits wallet websocket and marks orders paid as payments
/// arrive. Reconnects with exponential backoff (1 s … 60 s).
pub async fn lnbits_payment_websocket(state: AppState) {
    let mut delay = 1;
    loop {
        match watch_once(&state, &mut delay).await {
            Ok(()) => tracing::warn!("LNbits wallet websocket closed"),
            Err(e) => tracing::warn!("LNbits wallet websocket error: {e:#}"),
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(60);
    }
}

async fn watch_once(state: &AppState, delay: &mut u64) -> anyhow::Result<()> {
    let url = state.lnbits.wallet_websocket_url().await?;
    tracing::info!("Connecting to LNbits wallet websocket");
    let (ws, _) = tokio_tungstenite::connect_async(url.as_str()).await?;
    tracing::info!("LNbits wallet websocket connected");
    *delay = 1;

    let (mut tx, mut rx) = ws.split();
    let mut ping = tokio::time::interval(Duration::from_secs(20));
    ping.tick().await;
    let mut awaiting_pong = false;

    loop {
        tokio::select! {
            _ = ping.tick() => {
                if awaiting_pong {
                    anyhow::bail!("no pong within 20s");
                }
                tx.send(Message::Ping(Vec::new().into())).await?;
                awaiting_pong = true;
            }
            msg = rx.next() => {
                let text = match msg {
                    None => return Ok(()),
                    Some(Err(e)) => return Err(e.into()),
                    Some(Ok(Message::Pong(_))) => { awaiting_pong = false; continue; }
                    Some(Ok(Message::Close(_))) => return Ok(()),
                    Some(Ok(Message::Text(t))) => t.to_string(),
                    Some(Ok(Message::Binary(b))) => String::from_utf8_lossy(&b).into_owned(),
                    Some(Ok(_)) => continue,
                };
                awaiting_pong = false;
                let Some(payment_hash) = extract_payment_hash_str(&text) else {
                    tracing::debug!("LNbits websocket message without payment hash: {text}");
                    continue;
                };
                if let Err(e) = service::handle_payment_confirmed(state, &payment_hash).await {
                    tracing::warn!("Confirming payment {payment_hash} failed: {e:?}");
                }
            }
        }
    }
}
