use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub(super) const LARGE_SECTION_BYTES: usize = 20 * 1024;

#[derive(Default)]
pub struct PromptSectionTracker {
    seen: HashSet<[u8; 32]>,
    appended_bytes: usize,
}

impl PromptSectionTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, label: &str, content: &str) -> bool {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return false;
        }
        let digest = hash_content(content);
        if !self.seen.insert(digest) {
            tracing::warn!(
                target: "agentdesk.prompt_section_dedupe",
                section = %label,
                bytes = content.len(),
                "dropping duplicate prompt section — same hash already appended this build"
            );
            return false;
        }
        if content.len() >= LARGE_SECTION_BYTES {
            tracing::warn!(
                target: "agentdesk.prompt_section_dedupe",
                section = %label,
                bytes = content.len(),
                threshold = LARGE_SECTION_BYTES,
                "large prompt section appended — investigate trimming or moving to attachment"
            );
        }
        self.appended_bytes += content.len();
        true
    }

    pub fn appended_bytes(&self) -> usize {
        self.appended_bytes
    }
}

fn hash_content(content: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let result = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}
