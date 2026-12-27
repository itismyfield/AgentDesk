use std::fmt;
use std::str::FromStr;

pub fn is_valid_bot_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UtilityBotRole {
    Command = 0,
    Notify = 1,
}

impl UtilityBotRole {
    pub const ALL: [Self; 2] = [Self::Command, Self::Notify];

    pub const fn alias(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Notify => "notify",
        }
    }

    pub const fn legacy_alias(self) -> Option<&'static str> {
        match self {
            Self::Command => Some("announce"),
            Self::Notify => None,
        }
    }

    pub fn from_alias(alias: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|role| role.alias() == alias || role.legacy_alias() == Some(alias))
    }

    pub fn canonical_alias(bot: &str) -> &str {
        Self::from_alias(bot).map_or(bot, |role| role.alias())
    }

    pub const fn credential_label(self) -> &'static str {
        match self {
            Self::Command => "credential/command_bot_token",
            Self::Notify => "credential/notify_bot_token",
        }
    }

    pub const fn log_emoji(self) -> &'static str {
        match self {
            Self::Command => "📢",
            Self::Notify => "🔔",
        }
    }

    pub const fn uses_attachment_for_oversize(self) -> bool {
        match self {
            Self::Command => true,
            Self::Notify => false,
        }
    }
}

impl fmt::Display for UtilityBotRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.alias())
    }
}

impl FromStr for UtilityBotRole {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_alias(value).ok_or(())
    }
}
