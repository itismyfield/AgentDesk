use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTokenUsage {
    pub input_tokens: u64,
    pub cache_create_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
}

impl TurnTokenUsage {
    pub fn context_occupancy_input_tokens(self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_create_tokens)
            .saturating_add(self.cache_read_tokens)
    }

    pub fn context_tokens(self) -> Option<u64> {
        Some(self.context_occupancy_input_tokens()).filter(|total| *total > 0)
    }
}
