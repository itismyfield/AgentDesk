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

#[cfg(test)]
mod tests {
    use super::UtilityBotRole;

    #[test]
    fn utility_bot_role_aliases_round_trip_and_are_unique() {
        let aliases = UtilityBotRole::ALL.map(UtilityBotRole::alias);
        assert_eq!(aliases, ["command", "notify"]);
        assert_ne!(aliases[0], aliases[1]);

        for role in UtilityBotRole::ALL {
            assert_eq!(UtilityBotRole::from_alias(role.alias()), Some(role));
            assert_eq!(role.alias().parse(), Ok(role));
        }
        assert_eq!(
            UtilityBotRole::from_alias("announce"),
            Some(UtilityBotRole::Command)
        );
        assert_eq!(UtilityBotRole::canonical_alias("announce"), "command");
        assert_eq!(UtilityBotRole::canonical_alias("claude"), "claude");
        assert_eq!(UtilityBotRole::from_alias("unknown"), None);
        assert_eq!(UtilityBotRole::from_alias(" notify "), None);
    }

    #[test]
    fn utility_bot_role_metadata_is_exhaustive() {
        let metadata = UtilityBotRole::ALL.map(|role| {
            (
                role.alias(),
                role.credential_label(),
                role.log_emoji(),
                role.uses_attachment_for_oversize(),
            )
        });
        assert_eq!(
            metadata,
            [
                ("command", "credential/command_bot_token", "📢", true,),
                ("notify", "credential/notify_bot_token", "🔔", false),
            ]
        );
    }
}
