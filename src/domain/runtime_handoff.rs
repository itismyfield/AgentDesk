use super::{host_observation::HostKindMarker, provider::ProviderKind};

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RuntimeHandoffKind {
        LegacyTmuxWrapper => "legacy_tmux_wrapper",
        ClaudeTui => "claude_tui",
        CodexTui => "codex_tui",
    }
    pub fn as_str(self) -> &'static str
);

impl RuntimeHandoffKind {
    pub fn from_label(value: &str) -> Option<Self> {
        [Self::LegacyTmuxWrapper, Self::ClaudeTui, Self::CodexTui]
            .into_iter()
            .find(|kind| kind.as_str() == value.trim())
    }

    pub fn permits(self, provider: &ProviderKind) -> bool {
        match self {
            Self::LegacyTmuxWrapper => true,
            Self::ClaudeTui => *provider == ProviderKind::Claude,
            Self::CodexTui => *provider == ProviderKind::Codex,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTrace {
    pub marker: HostKindMarker,
    pub runtime: Result<Option<RuntimeHandoffKind>, String>,
}

impl LocalTrace {
    pub fn from_markers(
        marker: HostKindMarker,
        runtime: Result<Option<RuntimeHandoffKind>, String>,
    ) -> Self {
        match marker {
            HostKindMarker::Unrecognized(raw) if raw.trim() == "tmux" => Self {
                marker: HostKindMarker::Absent,
                runtime,
            },
            marker if marker.is_retired() => Self {
                marker: HostKindMarker::Absent,
                runtime: runtime
                    .map(|kind| kind.filter(|k| *k == RuntimeHandoffKind::LegacyTmuxWrapper)),
            },
            marker => Self { marker, runtime },
        }
    }
}
