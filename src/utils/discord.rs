use sha2::{Digest, Sha256};

pub fn is_discord_snowflake(value: &str) -> bool {
    let value = value.trim();
    value.len() >= 15 && value.bytes().all(|byte| byte.is_ascii_digit())
}

pub fn normalize_discord_snowflake(value: Option<&str>) -> Option<&str> {
    value
        .map(str::trim)
        .filter(|value| is_discord_snowflake(value))
}

pub fn parse_owner_id(owner_id: Option<&str>) -> Result<Option<u64>, String> {
    let Some(value) = owner_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };

    if !(17..=20).contains(&value.len()) || !value.chars().all(|ch| ch.is_ascii_digit()) {
        return Err("owner_id must be a Discord user id with 17-20 digits".to_string());
    }

    value
        .parse::<u64>()
        .map(Some)
        .map_err(|_| "owner_id must be a valid Discord user id".to_string())
}

/// Compute a short hash key from the bot token (first 16 chars of SHA-256 hex)
/// Uses "discord_" prefix to namespace Discord bot entries in settings.
pub fn discord_token_hash(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let result = hasher.finalize();
    format!("discord_{}", hex::encode(&result[..8]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_snowflake_requires_long_numeric_id() {
        let expected = Some("1900000000000847681");
        assert!(
            normalize_discord_snowflake(Some("1900000000000847681")) == expected,
            "plain snowflake should normalize to the fixture"
        );
        assert!(
            normalize_discord_snowflake(Some(" 1900000000000847681 ")) == expected,
            "space-padded snowflake should normalize to the fixture"
        );
        assert!(!is_discord_snowflake("123"));
        assert!(!is_discord_snowflake("guild-123"));
        assert!(!is_discord_snowflake(""));
    }

    #[test]
    fn token_hash_keeps_prefixed_eight_byte_sha256_hex() {
        assert_eq!(discord_token_hash("abc"), "discord_ba7816bf8f01cfea");
        assert_eq!(discord_token_hash(""), "discord_e3b0c44298fc1c14");
    }
}
