use sha2::{Digest, Sha256};

use crate::domain::human_input::{CARD_ORIGIN, RETAINED_RESEND_ORIGIN};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImessageSource(String, bool);

impl ImessageSource {
    pub fn from_guid(guid: &str) -> Option<Self> {
        if guid.is_empty()
            || guid.len() > 256
            || guid.trim() != guid
            || guid.chars().any(char::is_control)
        {
            return None;
        }
        let mut digest = Sha256::new();
        digest.update(b"agentdesk:agy:imessage-http:v1\0");
        digest.update(guid.as_bytes());
        Some(Self(format!("{:x}", digest.finalize()), false))
    }

    pub fn from_card(origin: &str) -> Option<Self> {
        let parts: Vec<_> = origin.split(':').collect();
        let [
            CARD_ORIGIN | RETAINED_RESEND_ORIGIN | "a2ui-modal",
            token,
            rev,
            index,
        ] = parts.as_slice()
        else {
            return None;
        };
        if token.len() != 32
            || !token.bytes().all(|b| b.is_ascii_hexdigit())
            || rev.strip_prefix('r')?.parse::<u64>().ok()? == 0
        {
            return None;
        }
        index.parse::<usize>().ok()?;
        let mut digest = Sha256::new();
        digest.update(b"agentdesk:agy:a2ui-card:v1\0");
        digest.update(origin.as_bytes());
        Some(Self(format!("{:x}", digest.finalize()), true))
    }

    pub fn digest(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgyTarget {
    pub(crate) destination: u64,
    pub(crate) logical_channel: u64,
}

impl AgyTarget {
    pub fn logical_channel(self) -> u64 {
        self.logical_channel
    }
}
