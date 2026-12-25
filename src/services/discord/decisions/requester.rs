use sha2::{Digest, Sha256};

pub(crate) const HEADER: &str = "x-agentdesk-decision-owner";

pub(crate) fn well_formed(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn hash(presented: &str) -> Option<String> {
    well_formed(presented).then(|| hex::encode(Sha256::digest(presented.as_bytes())))
}
