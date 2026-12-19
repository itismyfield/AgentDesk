use sha2::{Digest, Sha256};

pub fn echo_text(content: &str) -> &str {
    content.trim()
}

pub fn payload_sha256(payload: &str) -> String {
    hex::encode(Sha256::digest(payload.as_bytes()))
}
