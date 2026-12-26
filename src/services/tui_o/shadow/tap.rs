use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiOConfig {
    pub writer: WriterChannelsConfig,
    pub tool_cards: ToolCardsConfig,
    pub turn: crate::services::tui_o::turn_mode::TurnConfig,
    pub alert_channel_id: Option<u64>,
}

impl TuiOConfig {
    pub fn or_default(section: Option<&TuiOConfig>) -> &TuiOConfig {
        static DEFAULT: std::sync::LazyLock<TuiOConfig> =
            std::sync::LazyLock::new(Default::default);
        section.unwrap_or(&DEFAULT)
    }

    pub(crate) fn resolved(&self) -> TuiOConfig {
        let mut resolved = self.clone();
        resolved.writer.all_tui = Some(self.writer.all_tui());
        resolved.writer.late_adopt = Some(self.writer.late_adopt());
        resolved.turn.all_owned = Some(self.turn.all_owned());
        resolved
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolCardsConfig {
    pub enabled: bool,
}

impl Default for ToolCardsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WriterChannelsConfig {
    pub channels: std::collections::BTreeSet<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_tui: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub late_adopt: Option<bool>,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub dormant_channels: std::collections::BTreeSet<u64>,
}

impl WriterChannelsConfig {
    pub(crate) fn all_tui(&self) -> bool {
        self.all_tui.unwrap_or(self.channels.is_empty())
    }

    pub fn late_adopt(&self) -> bool {
        self.late_adopt.unwrap_or(true)
    }
}
