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

pub const MAX_DISCORD_RECIPIENT_IDS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordRecipientIdListError {
    TooMany,
    InvalidOrDuplicate,
}

pub fn normalize_discord_recipient_ids(
    user_ids: &[String],
) -> Result<Vec<String>, DiscordRecipientIdListError> {
    if user_ids.len() > MAX_DISCORD_RECIPIENT_IDS {
        return Err(DiscordRecipientIdListError::TooMany);
    }
    let mut normalized = Vec::with_capacity(user_ids.len());
    for user_id in user_ids {
        let user_id = user_id.trim();
        let valid = !user_id.is_empty()
            && !user_id.starts_with('0')
            && user_id.bytes().all(|byte| byte.is_ascii_digit())
            && user_id.parse::<u64>().is_ok_and(|value| value > 0)
            && !normalized.iter().any(|existing| existing == user_id);
        if !valid {
            return Err(DiscordRecipientIdListError::InvalidOrDuplicate);
        }
        normalized.push(user_id.to_string());
    }
    Ok(normalized)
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

    #[test]
    fn recipient_ids_are_trimmed_ordered_and_unique() {
        assert_eq!(
            normalize_discord_recipient_ids(&[
                " 900000000000084765 ".to_string(),
                "1469509284508340277".to_string(),
            ])
            .unwrap(),
            vec![
                "900000000000084765".to_string(),
                "1469509284508340277".to_string(),
            ]
        );
        assert_eq!(
            normalize_discord_recipient_ids(&[
                "900000000000084765".to_string(),
                "900000000000084765".to_string(),
            ]),
            Err(DiscordRecipientIdListError::InvalidOrDuplicate)
        );
    }

    #[test]
    fn recipient_ids_enforce_the_shared_limit() {
        let ids = (1..=MAX_DISCORD_RECIPIENT_IDS + 1)
            .map(|value| value.to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            normalize_discord_recipient_ids(&ids),
            Err(DiscordRecipientIdListError::TooMany)
        );
    }

    #[test]
    fn setup_owner_id_has_one_parser() {
        for source in [
            include_str!("../cli/init.rs"),
            include_str!("../services/onboarding/mod.rs"),
        ] {
            assert!(!source.contains("fn parse_owner_id("));
            assert!(source.contains("crate::utils::discord::parse_owner_id"));
        }
        assert_eq!(parse_owner_id(None), Ok(None));
        assert_eq!(parse_owner_id(Some("  ")), Ok(None));
        assert_eq!(
            parse_owner_id(Some(" 12345678901234567 ")),
            Ok(Some(12_345_678_901_234_567))
        );
        let digits = "owner_id must be a Discord user id with 17-20 digits".to_string();
        assert_eq!(parse_owner_id(Some("1234567890123456\u{663}")), Err(digits));
        assert_eq!(
            parse_owner_id(Some("18446744073709551616")),
            Err("owner_id must be a valid Discord user id".to_string())
        );
    }
}
