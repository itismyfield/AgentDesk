//! Discord button custom-id codec for the manual-steer action handle, and its random issuance.

pub(crate) use super::handle_value::ActionHandle;

#[cfg(test)]
const CUSTOM_ID_PREFIX: &str = "msteer:";
const CUSTOM_ID_VERSION: &str = "v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CustomIdError {
    /// The custom-id belongs to another component.
    NotManualSteer,
    UnsupportedVersion,
    MalformedHandle,
}

impl ActionHandle {
    pub(crate) fn generate() -> Self {
        loop {
            if let Some(handle) = Self::from_bytes(rand::random()) {
                return handle;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn to_custom_id(self) -> String {
        self.to_namespaced_id(CUSTOM_ID_PREFIX)
    }

    #[cfg(test)]
    pub(crate) fn parse_custom_id(custom_id: &str) -> Result<Self, CustomIdError> {
        Self::parse_namespaced_id(custom_id, CUSTOM_ID_PREFIX)
    }

    pub(crate) fn to_namespaced_id(self, prefix: &str) -> String {
        format!("{prefix}{CUSTOM_ID_VERSION}:{}", self.to_hex())
    }

    pub(crate) fn parse_namespaced_id(
        custom_id: &str,
        prefix: &str,
    ) -> Result<Self, CustomIdError> {
        let rest = custom_id
            .strip_prefix(prefix)
            .ok_or(CustomIdError::NotManualSteer)?;
        let handle = rest
            .strip_prefix(CUSTOM_ID_VERSION)
            .and_then(|tail| tail.strip_prefix(':'))
            .ok_or(CustomIdError::UnsupportedVersion)?;
        Self::from_hex(handle).ok_or(CustomIdError::MalformedHandle)
    }
}

#[cfg(test)]
mod tests {
    use super::super::handle_value::HANDLE_BYTES;
    use super::*;

    #[test]
    fn custom_id_round_trips_to_the_same_handle_within_discord_limit() {
        for _ in 0..64 {
            let handle = ActionHandle::generate();
            let custom_id = handle.to_custom_id();
            assert!(
                custom_id.len() <= 100,
                "Discord caps custom_id at 100: {custom_id}"
            );
            assert_eq!(ActionHandle::parse_custom_id(&custom_id), Ok(handle));
        }
    }

    #[test]
    fn custom_id_parse_rejects_foreign_versioned_and_malformed_ids() {
        let valid = ActionHandle::from_bytes([0xab; HANDLE_BYTES])
            .unwrap()
            .to_custom_id();
        let hex = &valid["msteer:v1:".len()..];
        let cases = [
            (
                "idle-recap:clear:1".to_string(),
                CustomIdError::NotManualSteer,
            ),
            (format!("MSTEER:v1:{hex}"), CustomIdError::NotManualSteer),
            (
                format!("msteer:v2:{hex}"),
                CustomIdError::UnsupportedVersion,
            ),
            (format!("msteer:v1{hex}"), CustomIdError::UnsupportedVersion),
            (
                format!("msteer:v1:{}", hex.to_uppercase()),
                CustomIdError::MalformedHandle,
            ),
            (
                format!("msteer:v1:{}", &hex[1..]),
                CustomIdError::MalformedHandle,
            ),
            (format!("msteer:v1:{hex}0"), CustomIdError::MalformedHandle),
            (format!("msteer:v1:{hex} "), CustomIdError::MalformedHandle),
            (
                format!("msteer:v1:+{}", &hex[1..]),
                CustomIdError::MalformedHandle,
            ),
            (
                format!("msteer:v1:{}", "0".repeat(32)),
                CustomIdError::MalformedHandle,
            ),
            ("msteer:v1:".to_string(), CustomIdError::MalformedHandle),
        ];
        for (custom_id, expected) in cases {
            assert_eq!(
                ActionHandle::parse_custom_id(&custom_id),
                Err(expected),
                "{custom_id}"
            );
        }
    }
}
