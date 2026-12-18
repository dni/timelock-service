//! BIP46 timelocked P2WSH addresses (fidelity bonds).
//!
//! Index `i` (0..=959) locks until the first of month `i` counted from
//! January 2020, UTC midnight. Keys live at `m/84'/0'/0'/2/{i}` (mainnet).

use anyhow::{Context, Result, bail};
use bitcoin::bip32::{DerivationPath, Xpriv, Xpub};
use bitcoin::hashes::{Hash, sha256};
use bitcoin::secp256k1::{All, Secp256k1, SecretKey};
use bitcoin::{Address, Network, ScriptBuf, WScriptHash};
use std::str::FromStr;

pub const MAX_INDEX: i64 = 959;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelockBond {
    pub index: i64,
    pub timelock_ts: i64,
    pub address: String,
    pub pubkey_hex: String,
    pub witness_script_hex: String,
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// BIP46 index → UNIX timestamp of the first of the encoded month (UTC).
pub fn index_to_timelock_ts(index: i64) -> Result<i64> {
    if !(0..=MAX_INDEX).contains(&index) {
        bail!("BIP46 index must be between 0 and {MAX_INDEX}, got {index}");
    }
    Ok(days_from_civil(2020 + index / 12, index % 12 + 1, 1) * 86_400)
}

pub fn derivation_path(index: i64) -> Result<DerivationPath> {
    index_to_timelock_ts(index)?;
    Ok(DerivationPath::from_str(&format!("m/84'/0'/0'/2/{index}"))?)
}

/// `<locktime> OP_CHECKLOCKTIMEVERIFY OP_DROP <pubkey> OP_CHECKSIG`, with the
/// locktime as 4 little-endian bytes (5 past 2^31-1), byte-exact with the
/// `bip46` reference library.
pub fn witness_script(timelock_ts: i64, pubkey: &[u8]) -> Vec<u8> {
    let size = if timelock_ts <= i32::MAX as i64 { 4 } else { 5 };
    let mut script = Vec::with_capacity(size + 4 + pubkey.len());
    script.push(size as u8);
    script.extend_from_slice(&timelock_ts.to_le_bytes()[..size]);
    script.extend_from_slice(&[0xb1, 0x75]); // OP_CLTV OP_DROP
    script.push(pubkey.len() as u8);
    script.extend_from_slice(pubkey);
    script.push(0xac); // OP_CHECKSIG
    script
}

pub fn p2wsh_address(witness_script: &[u8]) -> String {
    let hash = WScriptHash::from_byte_array(sha256::Hash::hash(witness_script).to_byte_array());
    Address::from_script(&ScriptBuf::new_p2wsh(&hash), Network::Bitcoin)
        .expect("a P2WSH script always has an address")
        .to_string()
}

fn bond_for_pubkey(index: i64, pubkey: &[u8]) -> Result<TimelockBond> {
    let timelock_ts = index_to_timelock_ts(index)?;
    let ws = witness_script(timelock_ts, pubkey);
    Ok(TimelockBond {
        index,
        timelock_ts,
        address: p2wsh_address(&ws),
        pubkey_hex: hex::encode(pubkey),
        witness_script_hex: hex::encode(&ws),
    })
}

/// Private key for bond `index` from the master xprv.
pub fn derive_secret_key(secp: &Secp256k1<All>, xprv: &str, index: i64) -> Result<SecretKey> {
    let master = Xpriv::from_str(xprv.trim()).context("invalid BIP46_XPRV")?;
    Ok(master
        .derive_priv(secp, &derivation_path(index)?)?
        .private_key)
}

/// Full derivation from the master xprv: `m/84'/0'/0'/2/{index}`.
pub fn derive_bond_from_xprv(xprv: &str, index: i64) -> Result<TimelockBond> {
    let secp = Secp256k1::new();
    let sk = derive_secret_key(&secp, xprv, index)?;
    bond_for_pubkey(index, &sk.public_key(&secp).serialize())
}

/// Public-only derivation from the account xpub (`m/84'/0'/0'`): `m/2/{index}`.
pub fn derive_bond_from_xpub(xpub: &str, index: i64) -> Result<TimelockBond> {
    index_to_timelock_ts(index)?;
    let secp = Secp256k1::new();
    let account = Xpub::from_str(xpub.trim()).context("invalid xpub")?;
    let path = DerivationPath::from_str(&format!("m/2/{index}"))?;
    let pubkey = account.derive_pub(&secp, &path)?.public_key;
    bond_for_pubkey(index, &pubkey.serialize())
}

/// First index from `current_index` that expires at least `duration_months`
/// (30-day months) from `now`.
pub fn next_available_index(current_index: i64, duration_months: i64, now: i64) -> Result<i64> {
    for idx in current_index.max(0)..=MAX_INDEX {
        let ts = index_to_timelock_ts(idx)?;
        let months_from_now = (ts - now) as f64 / (30.0 * 24.0 * 3600.0);
        if months_from_now >= duration_months as f64 {
            return Ok(idx);
        }
    }
    bail!("No valid BIP46 index found for the requested duration")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Official BIP46 test vectors (chris-belcher/timelocked-addresses-fidelity-bond-bip-testvectors),
    // mnemonic "abandon ×11 about".
    pub const ROOT_XPRV: &str = "xprv9s21ZrQH143K3GJpoapnV8SFfukcVBSfeCficPSGfubmSFDxo1kuHnLisriDvSnRRuL2Qrg5ggqHKNVpxR86QEC8w35uxmGoggxtQTPvfUu";

    #[test]
    fn timestamps() {
        assert_eq!(index_to_timelock_ts(0).unwrap(), 1_577_836_800);
        assert_eq!(index_to_timelock_ts(1).unwrap(), 1_580_515_200);
        assert_eq!(index_to_timelock_ts(12).unwrap(), 1_609_459_200);
        assert_eq!(index_to_timelock_ts(72).unwrap(), 1_767_225_600);
        assert_eq!(index_to_timelock_ts(959).unwrap(), 4_099_766_400); // 2099-12-01
        assert!(index_to_timelock_ts(-1).is_err());
        assert!(index_to_timelock_ts(960).is_err());
    }

    #[test]
    fn first_vector() {
        let bond = derive_bond_from_xprv(ROOT_XPRV, 0).unwrap();
        assert_eq!(
            bond.pubkey_hex,
            "02a1b09f93073c63f205086440898141c0c3c6d24f69a18db608224bcf143fa011"
        );
        assert_eq!(
            bond.witness_script_hex,
            "0400e10b5eb1752102a1b09f93073c63f205086440898141c0c3c6d24f69a18db608224bcf143fa011ac"
        );
        assert_eq!(
            bond.address,
            "bc1qhhhf29f4nlyalyfrrpfrknxj9uwqk4qsyvkujsa7w0ulfur78xkspsqn84"
        );
    }

    #[test]
    fn second_vector() {
        let bond = derive_bond_from_xprv(ROOT_XPRV, 1).unwrap();
        assert_eq!(
            bond.pubkey_hex,
            "02599f6db8b33265a44200fef0be79c927398ed0b46c6a82fa6ddaa5be2714002d"
        );
        assert!(bond.witness_script_hex.starts_with("0480bf345eb175"));
    }

    #[test]
    fn xpub_matches_xprv() {
        let secp = Secp256k1::new();
        let master = Xpriv::from_str(ROOT_XPRV).unwrap();
        let account = master
            .derive_priv(&secp, &DerivationPath::from_str("m/84'/0'/0'").unwrap())
            .unwrap();
        let xpub = Xpub::from_priv(&secp, &account).to_string();
        for idx in [0, 72, 959] {
            assert_eq!(
                derive_bond_from_xpub(&xpub, idx).unwrap(),
                derive_bond_from_xprv(ROOT_XPRV, idx).unwrap()
            );
        }
    }

    #[test]
    fn five_byte_locktime_after_2038() {
        let ws = witness_script(index_to_timelock_ts(959).unwrap(), &[2; 33]);
        assert_eq!(ws[0], 5);
        assert_eq!(*ws.last().unwrap(), 0xac);
    }

    #[test]
    fn next_index() {
        let now = 1_767_225_600; // 2026-01-01
        assert_eq!(next_available_index(0, 12, now).unwrap(), 84); // 2027-01-01 (365 days ≥ 12 × 30)
        assert_eq!(next_available_index(0, 0, now).unwrap(), 72);
        assert!(next_available_index(0, 2000, now).is_err());
    }
}
