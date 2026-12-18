//! AES-256-GCM, compatible with Python's `AESGCM` and the browser's WebCrypto:
//! ciphertext and 16-byte tag concatenated, base64; 12-byte nonce as hex.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use rand::RngCore;

/// Encrypts `data` with a 32-byte key. Returns `(ciphertext_b64, nonce_hex)`.
pub fn encrypt(data: &[u8], key: &[u8; 32]) -> (String, String) {
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key));
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), data)
        .expect("AES-GCM encryption of an in-memory buffer cannot fail");
    (B64.encode(ct), hex::encode(nonce))
}

pub fn decrypt(ciphertext_b64: &str, nonce_hex: &str, key: &[u8; 32]) -> Result<Vec<u8>> {
    let nonce = hex::decode(nonce_hex).context("nonce is not hex")?;
    if nonce.len() != 12 {
        return Err(anyhow!("nonce must be 12 bytes"));
    }
    let ct = B64
        .decode(ciphertext_b64)
        .context("ciphertext is not base64")?;
    Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key))
        .decrypt(Nonce::from_slice(&nonce), ct.as_ref())
        .map_err(|_| anyhow!("AES-GCM decryption failed (wrong key or corrupted data)"))
}

/// Certificate JSON encrypted under the Lightning preimage.
pub fn encrypt_cert(cert_json: &str, preimage: &[u8; 32]) -> (String, String) {
    encrypt(cert_json.as_bytes(), preimage)
}

pub fn decrypt_cert(ciphertext_b64: &str, nonce_hex: &str, preimage: &[u8; 32]) -> Result<String> {
    Ok(String::from_utf8(decrypt(
        ciphertext_b64,
        nonce_hex,
        preimage,
    )?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let key = [7u8; 32];
        let (ct, nonce) = encrypt_cert(r#"{"kind":30600}"#, &key);
        assert_eq!(nonce.len(), 24);
        assert_eq!(
            decrypt_cert(&ct, &nonce, &key).unwrap(),
            r#"{"kind":30600}"#
        );
    }

    #[test]
    fn wrong_key_fails() {
        let (ct, nonce) = encrypt_cert("x", &[1u8; 32]);
        assert!(decrypt_cert(&ct, &nonce, &[2u8; 32]).is_err());
    }

    /// Ciphertext made by Python's `AESGCM` must decrypt here (stored data).
    #[test]
    fn decrypts_python_ciphertext() {
        let key: [u8; 32] = hex::decode(PY_KEY).unwrap().try_into().unwrap();
        assert_eq!(decrypt(PY_CT, PY_NONCE, &key).unwrap(), b"timelock");
    }

    const PY_KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const PY_NONCE: &str = "967e0b090bbf4079d1f0a5b8";
    const PY_CT: &str = "LQp79NCjPRSDkCRwYNnuZ8hQqZNaqxiS";
}
