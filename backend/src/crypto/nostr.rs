//! Nostr public key normalisation (npub1… bech32 or hex → lowercase hex).

use bitcoin::bech32;

pub fn normalize_public_key(key: &str) -> Result<String, String> {
    let key = key.trim();
    if key.starts_with("npub1") {
        let (hrp, data) = bech32::decode(key).map_err(|_| "Key is not valid npub1.".to_string())?;
        if hrp.as_str() != "npub" || data.len() != 32 {
            return Err("Key is not valid npub1.".into());
        }
        return Ok(hex::encode(data));
    }
    if key.len() != 64 {
        return Err("Key has wrong length (expected 64 hex chars).".into());
    }
    if !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Key is not valid hex.".into());
    }
    Ok(key.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_passthrough() {
        let key = "a".repeat(64);
        assert_eq!(normalize_public_key(&key).unwrap(), key);
        assert_eq!(
            normalize_public_key(&"AB".repeat(32)).unwrap(),
            "ab".repeat(32)
        );
    }

    #[test]
    fn npub() {
        // NIP-19 example
        assert_eq!(
            normalize_public_key("npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg")
                .unwrap(),
            "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e"
        );
    }

    #[test]
    fn invalid() {
        assert!(normalize_public_key("tooshort").is_err());
        assert!(normalize_public_key(&"g".repeat(64)).is_err());
        assert!(normalize_public_key("npub1xyz").is_err());
    }
}
