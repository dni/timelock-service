//! Certificate signature (`cert_sig`): a Bitcoin signed message by the bond key
//! over `fidelity-bond-cert|{npub_hex}|{expiry}`. Byte-compatible with
//! timelock-wallet's certificate.ts.

use anyhow::Result;
use base64::Engine;
use bitcoin::secp256k1::{Message, Secp256k1};
use sha2::{Digest, Sha256};

use super::bip46;

const BITCOIN_MSG_MAGIC: &[u8] = b"Bitcoin Signed Message:\n";

fn compact_size(n: usize) -> Vec<u8> {
    match n {
        0..=252 => vec![n as u8],
        253..=0xffff => vec![253, n as u8, (n >> 8) as u8],
        0x1_0000..=0xffff_ffff => {
            let mut v = vec![254];
            v.extend_from_slice(&(n as u32).to_le_bytes());
            v
        }
        _ => {
            let mut v = vec![255];
            v.extend_from_slice(&(n as u64).to_le_bytes());
            v
        }
    }
}

/// Double SHA-256 of the "Bitcoin Signed Message" envelope.
pub fn bitcoin_message_hash(message: &str) -> [u8; 32] {
    let mut payload = vec![BITCOIN_MSG_MAGIC.len() as u8];
    payload.extend_from_slice(BITCOIN_MSG_MAGIC);
    payload.extend(compact_size(message.len()));
    payload.extend_from_slice(message.as_bytes());
    Sha256::digest(Sha256::digest(&payload)).into()
}

pub fn build_cert_message(npub_hex: &str, expiry: i64) -> String {
    format!("fidelity-bond-cert|{npub_hex}|{expiry}")
}

/// Base64 of a 65-byte signature: header `0x1f + recovery_id` (compressed key)
/// followed by the 64-byte compact `r||s`. RFC 6979 nonces make it deterministic.
pub fn sign_bond_cert(xprv: &str, index: i64, npub_hex: &str, expiry: i64) -> Result<String> {
    let secp = Secp256k1::new();
    let sk = bip46::derive_secret_key(&secp, xprv, index)?;
    let digest = bitcoin_message_hash(&build_cert_message(npub_hex, expiry));
    let sig = secp.sign_ecdsa_recoverable(&Message::from_digest(digest), &sk);
    let (recid, compact) = sig.serialize_compact();
    let mut out = Vec::with_capacity(65);
    out.push(0x1f + recid.to_i32() as u8);
    out.extend_from_slice(&compact);
    Ok(base64::engine::general_purpose::STANDARD.encode(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitcoin::secp256k1::ecdsa::{RecoverableSignature, RecoveryId};

    const ROOT_XPRV: &str = "xprv9s21ZrQH143K3GJpoapnV8SFfukcVBSfeCficPSGfubmSFDxo1kuHnLisriDvSnRRuL2Qrg5ggqHKNVpxR86QEC8w35uxmGoggxtQTPvfUu";

    #[test]
    fn message_format() {
        assert_eq!(
            build_cert_message("aabbcc", 12345),
            "fidelity-bond-cert|aabbcc|12345"
        );
    }

    #[test]
    fn message_hash() {
        // the same digest bitcoinjs-message / Electrum produce for this message
        assert_eq!(
            hex::encode(bitcoin_message_hash("hello")),
            hex::encode(bitcoin::sign_message::signed_msg_hash("hello").to_byte_array())
        );
        assert_ne!(bitcoin_message_hash("hello"), bitcoin_message_hash("world"));
    }

    /// The Python service produced exactly this signature for these inputs
    /// (coincurve, RFC 6979): the port must stay byte-identical.
    #[test]
    fn matches_python_reference() {
        let sig = sign_bond_cert(ROOT_XPRV, 72, &"a".repeat(64), 1_767_225_600).unwrap();
        assert_eq!(sig, PYTHON_SIG_72);
    }

    #[test]
    fn recovers_bond_pubkey() {
        let npub = "b".repeat(64);
        let sig = sign_bond_cert(ROOT_XPRV, 0, &npub, 1_577_836_800).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(sig)
            .unwrap();
        assert_eq!(bytes.len(), 65);
        assert!((0x1f..=0x22).contains(&bytes[0]));

        let secp = Secp256k1::new();
        let recid = RecoveryId::from_i32((bytes[0] - 0x1f) as i32).unwrap();
        let rsig = RecoverableSignature::from_compact(&bytes[1..], recid).unwrap();
        let digest = bitcoin_message_hash(&build_cert_message(&npub, 1_577_836_800));
        let pubkey = secp
            .recover_ecdsa(&Message::from_digest(digest), &rsig)
            .unwrap();
        assert_eq!(
            hex::encode(pubkey.serialize()),
            "02a1b09f93073c63f205086440898141c0c3c6d24f69a18db608224bcf143fa011"
        );
    }

    use bitcoin::hashes::Hash;
    const PYTHON_SIG_72: &str =
        "IIC2N8oq7NZXIs44A3EdNadLAT/pZD+VlvJ7gr/NHdOBVDd3HOV/tgukYtKakrtT7qb/BBsxwzuoRmsg4pr/VPM=";
}
