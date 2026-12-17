use serde::{Deserialize, Serialize};

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RuntimeHandoffKind {
        LegacyTmuxWrapper => "legacy_tmux_wrapper",
        ClaudeTui => "claude_tui",
        CodexTui => "codex_tui",
        ProcessBackend => "process_backend",
    }
    pub fn as_str(self) -> &'static str
);

impl RuntimeHandoffKind {
    pub fn from_label(value: &str) -> Option<Self> {
        match value.trim() {
            "legacy_tmux_wrapper" => Some(Self::LegacyTmuxWrapper),
            "claude_tui" => Some(Self::ClaudeTui),
            "codex_tui" => Some(Self::CodexTui),
            "process_backend" => Some(Self::ProcessBackend),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LegacyTmuxWrapper => "legacy tmux wrapper",
            Self::ClaudeTui => "Claude TUI",
            Self::CodexTui => "Codex TUI",
            Self::ProcessBackend => "ProcessBackend",
        }
    }

    pub fn is_retired_pipe(self) -> bool {
        matches!(self, Self::LegacyTmuxWrapper | Self::ProcessBackend)
    }

    pub fn requires_input_fifo(self) -> bool {
        matches!(self, Self::LegacyTmuxWrapper)
    }
}
