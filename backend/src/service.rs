//! Bond management and the order lifecycle.

use anyhow::{Context, anyhow};
use rand::RngCore;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::crypto::{aes, bip46, certificate, nostr};
use crate::db::{self, Bond, Order, bond_status, order_state};
use crate::error::{ServiceError, invalid};
use crate::{AppState, now};

type Result<T> = std::result::Result<T, ServiceError>;

pub struct NewBond {
    pub name: String,
    pub description: String,
    pub max_slots: i64,
    pub bond_sats: i64,
    pub fee_rate: f64,
    pub timelock_index: Option<i64>,
    pub timelock_duration_months: Option<i64>,
}

/// The certificate the payer decrypts. Field order is part of the format.
#[derive(Serialize)]
struct CertData<'a> {
    beneficiary_pubkey: &'a str,
    cert_sig: &'a str,
    utxo: &'a str,
    timelock_index: i64,
    expiry: i64,
}

fn payment_webhook_url(state: &AppState) -> String {
    let base = state.settings.service_base_url.trim_end_matches('/');
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("secret", &state.settings.lnbits_webhook_secret)
        .finish();
    format!("{base}/api/v1/webhook/payment?{query}")
}

/// Stored as `nonce_hex:ciphertext_b64` under PREIMAGE_ENCRYPTION_KEY.
fn encrypt_preimage(state: &AppState, preimage: &[u8; 32]) -> String {
    let (ct, nonce) = aes::encrypt(preimage, &state.settings.preimage_encryption_key);
    format!("{nonce}:{ct}")
}

fn decrypt_preimage(state: &AppState, enc: &str) -> anyhow::Result<[u8; 32]> {
    let (nonce, ct) = enc.split_once(':').context("malformed stored preimage")?;
    aes::decrypt(ct, nonce, &state.settings.preimage_encryption_key)?
        .try_into()
        .map_err(|_| anyhow!("stored preimage is not 32 bytes"))
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub async fn create_bond(state: &AppState, new: NewBond) -> Result<Bond> {
    if new.max_slots < 1 {
        return Err(invalid("max_slots must be at least 1"));
    }
    if new.bond_sats < 1 {
        return Err(invalid("bond_sats must be positive"));
    }
    let index = match (new.timelock_index, new.timelock_duration_months) {
        (Some(index), _) => index,
        (None, Some(months)) => {
            bip46::next_available_index(0, months, now()).map_err(|e| invalid(e.to_string()))?
        }
        (None, None) => {
            return Err(invalid(
                "Either timelock_index or timelock_duration_months is required",
            ));
        }
    };
    let derived = bip46::derive_bond_from_xprv(&state.settings.bip46_xprv, index).map_err(|e| {
        if bip46::index_to_timelock_ts(index).is_err() {
            invalid(e.to_string())
        } else {
            ServiceError::Internal(e)
        }
    })?;

    let bond = Bond {
        id: uuid::Uuid::new_v4().to_string(),
        name: new.name,
        description: new.description,
        max_slots: new.max_slots,
        bond_sats: new.bond_sats,
        fee_rate: new.fee_rate,
        timelock_index: index,
        timelock_expiry: derived.timelock_ts,
        timelocked_address: derived.address,
        bond_pubkey_hex: derived.pubkey_hex,
        witness_script_hex: derived.witness_script_hex,
        utxo_txid: None,
        utxo_vout: None,
        utxo_sats: None,
        status: bond_status::PENDING_FUNDING.into(),
        used_slots: 0,
        confirmed_at: None,
        created_at: now(),
    };
    db::insert_bond(&state.db, &bond).await?;
    tracing::info!(
        "Created bond {} at {} (index={index})",
        bond.id,
        bond.timelocked_address
    );
    Ok(bond)
}

/// Records the funding UTXO and puts the bond on sale.
pub async fn record_bond_utxo(
    state: &AppState,
    bond_id: &str,
    txid: &str,
    vout: i64,
    sats: Option<i64>,
) -> Result<Bond> {
    if !db::record_bond_utxo(&state.db, bond_id, txid, vout, sats, now()).await? {
        return Err(invalid(format!("Bond {bond_id} not found")));
    }
    tracing::info!("Bond {bond_id} UTXO recorded ({txid}:{vout}), now AVAILABLE");
    db::get_bond(&state.db, bond_id)
        .await?
        .ok_or_else(|| invalid(format!("Bond {bond_id} not found")))
}

/// Reserves a slot, signs and encrypts the certificate under a fresh preimage,
/// and creates the invoice for that preimage.
pub async fn create_order(state: &AppState, bond_id: &str, npub: &str) -> Result<(Order, Bond)> {
    let npub_hex = nostr::normalize_public_key(npub).map_err(invalid)?;

    let bond = db::get_bond(&state.db, bond_id)
        .await?
        .ok_or_else(|| invalid("Bond not found"))?;
    if bond.status != bond_status::AVAILABLE {
        return Err(invalid(format!("Bond is not available: {}", bond.status)));
    }
    let utxo = bond
        .utxo()
        .ok_or_else(|| invalid("Bond is not funded yet"))?;
    if bond.used_slots >= bond.max_slots {
        return Err(invalid("No slots available for this bond"));
    }

    let price_sats = bond.price_per_slot_sats();
    let bond_sats = bond.utxo_sats.unwrap_or(bond.bond_sats) / bond.max_slots;

    let mut preimage = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut preimage);

    let cert_sig = certificate::sign_bond_cert(
        &state.settings.bip46_xprv,
        bond.timelock_index,
        &npub_hex,
        bond.timelock_expiry,
    )?;
    let cert_json = serde_json::to_string(&CertData {
        beneficiary_pubkey: &npub_hex,
        cert_sig: &cert_sig,
        utxo: &utxo,
        timelock_index: bond.timelock_index,
        expiry: bond.timelock_expiry,
    })
    .map_err(anyhow::Error::from)?;
    let (encrypted_cert, cert_nonce) = aes::encrypt_cert(&cert_json, &preimage);

    if !db::reserve_slot(&state.db, bond_id).await? {
        return Err(invalid("No slots available for this bond"));
    }

    let expiry = state.settings.invoice_expiry_seconds;
    let invoice = match state
        .lnbits
        .create_invoice(
            price_sats,
            &format!("Fidelity bond certificate — {}", bond.name),
            &hex::encode(preimage),
            expiry,
            &payment_webhook_url(state),
        )
        .await
    {
        Ok(invoice) => invoice,
        Err(e) => {
            tracing::warn!("Lightning invoice creation failed: {e:#}");
            db::release_slot(&state.db, bond_id).await?;
            return Err(ServiceError::LightningUnavailable);
        }
    };

    let created_at = now();
    let order = Order {
        id: uuid::Uuid::new_v4().to_string(),
        bond_id: bond_id.to_string(),
        beneficiary_npub: npub_hex,
        bond_sats,
        price_sats,
        state: order_state::PENDING_PAYMENT.into(),
        preimage_hash: sha256_hex(&preimage),
        preimage_r_enc: encrypt_preimage(state, &preimage),
        payment_request: invoice.payment_request,
        encrypted_cert: Some(encrypted_cert),
        cert_nonce: Some(cert_nonce),
        lnbits_payment_hash: invoice.payment_hash,
        created_at,
        expires_at: created_at + expiry,
        paid_at: None,
    };
    if let Err(e) = db::insert_order(&state.db, &order).await {
        db::release_slot(&state.db, bond_id).await?;
        return Err(e.into());
    }
    tracing::info!(
        "Order {} created for npub={}... bond={bond_id}",
        order.id,
        &order.beneficiary_npub[..16]
    );
    let bond = db::get_bond(&state.db, bond_id).await?.unwrap_or(bond);
    Ok((order, bond))
}

/// Marks the order for `payment_hash` PAID. If LNbits settled the invoice with
/// a different preimage than ours, re-encrypts the certificate under the
/// preimage the payer actually holds.
pub async fn handle_payment_confirmed(state: &AppState, payment_hash: &str) -> Result<()> {
    let Some(order) = db::get_order_by_payment_hash(&state.db, payment_hash).await? else {
        tracing::warn!("Payment: no order for payment_hash={payment_hash}");
        return Ok(());
    };
    if order.state != order_state::PENDING_PAYMENT && order.state != order_state::PAID {
        tracing::info!(
            "Order {} already in state {}, skipping",
            order.id,
            order.state
        );
        return Ok(());
    }

    let actual = paid_invoice_preimage(state, payment_hash).await;
    let rekey = match actual {
        Some(actual) if sha256_hex(&actual) != order.preimage_hash => {
            let original = decrypt_preimage(state, &order.preimage_r_enc)?;
            let cert_json = aes::decrypt_cert(
                order.encrypted_cert.as_deref().unwrap_or_default(),
                order.cert_nonce.as_deref().unwrap_or_default(),
                &original,
            )?;
            let (cert, nonce) = aes::encrypt_cert(&cert_json, &actual);
            Some((
                cert,
                nonce,
                sha256_hex(&actual),
                encrypt_preimage(state, &actual),
            ))
        }
        _ => None,
    };

    if rekey.is_none() && order.state == order_state::PAID && order.paid_at.is_some() {
        tracing::info!("Order {} already in state PAID, skipping", order.id);
        return Ok(());
    }

    let paid_at = order.paid_at.unwrap_or_else(now);
    db::mark_order_paid(
        &state.db,
        &order.id,
        paid_at,
        rekey
            .as_ref()
            .map(|(c, n, h, e)| (c.as_str(), n.as_str(), h.as_str(), e.as_str())),
    )
    .await?;
    tracing::info!("Order {} PAID, cert ready for decryption", order.id);
    Ok(())
}

async fn paid_invoice_preimage(state: &AppState, payment_hash: &str) -> Option<[u8; 32]> {
    let invoice = match state.lnbits.check_invoice(payment_hash).await {
        Ok(invoice) => invoice,
        Err(e) => {
            tracing::warn!("Could not fetch LNbits preimage for {payment_hash}: {e:#}");
            return None;
        }
    };
    let preimage = crate::lnbits::invoice_preimage(&invoice);
    if preimage.is_none() {
        tracing::warn!("LNbits payment {payment_hash} has no valid preimage");
    }
    preimage
}

pub async fn paid_order_preimage(state: &AppState, order_id: &str) -> Result<String> {
    let order = db::get_order(&state.db, order_id)
        .await?
        .ok_or_else(|| invalid("Order not found"))?;
    if order.state != order_state::PAID {
        return Err(invalid("Order is not paid"));
    }
    Ok(hex::encode(decrypt_preimage(state, &order.preimage_r_enc)?))
}

/// Expires unpaid orders past their deadline and returns their slots.
pub async fn expire_pending_orders(state: &AppState) -> Result<usize> {
    let mut count = 0;
    for order in db::expired_pending_orders(&state.db, now()).await? {
        if db::expire_order(&state.db, &order.id).await? {
            db::release_slot(&state.db, &order.bond_id).await?;
            tracing::info!(
                "Order {} expired, slot returned to bond {}",
                order.id,
                order.bond_id
            );
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cert_json_layout() {
        let json = serde_json::to_string(&CertData {
            beneficiary_pubkey: "pk",
            cert_sig: "sig",
            utxo: "tx:0",
            timelock_index: 72,
            expiry: 1,
        })
        .unwrap();
        // same bytes as Python's json.dumps(..., separators=(",", ":"))
        assert_eq!(
            json,
            r#"{"beneficiary_pubkey":"pk","cert_sig":"sig","utxo":"tx:0","timelock_index":72,"expiry":1}"#
        );
    }

    #[test]
    fn price() {
        let mut b = Bond {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            max_slots: 10,
            bond_sats: 1_000_000,
            fee_rate: 0.08,
            timelock_index: 0,
            timelock_expiry: 0,
            timelocked_address: String::new(),
            bond_pubkey_hex: String::new(),
            witness_script_hex: String::new(),
            utxo_txid: None,
            utxo_vout: None,
            utxo_sats: None,
            status: bond_status::AVAILABLE.into(),
            used_slots: 3,
            confirmed_at: None,
            created_at: 0,
        };
        assert_eq!(b.price_per_slot_sats(), 108_000);
        assert_eq!(b.slots_available(), 7);
        b.max_slots = 3;
        b.bond_sats = 100;
        b.fee_rate = 0.1;
        assert_eq!(b.price_per_slot_sats(), 37); // ceil(36.67)
        b.status = bond_status::FULL.into();
        assert_eq!(b.slots_available(), 0);
    }
}
