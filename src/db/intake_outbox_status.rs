use std::fmt;
use std::str::FromStr;

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, sqlx::Type)]
    #[sqlx(type_name = "text", rename_all = "snake_case")]
    pub enum IntakeOutboxStatus {
        Pending => "pending",
        Claimed => "claimed",
        Accepted => "accepted",
        Spawned => "spawned",
        Dispatched => "dispatched",
        Unknown => "unknown",
        Done => "done",
        FailedPreAccept => "failed_pre_accept",
        FailedPostAccept => "failed_post_accept",
    }
    pub const fn as_str(self) -> &'static str
);

impl IntakeOutboxStatus {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 9] = [
        Self::Pending,
        Self::Claimed,
        Self::Accepted,
        Self::Spawned,
        Self::Dispatched,
        Self::Unknown,
        Self::Done,
        Self::FailedPreAccept,
        Self::FailedPostAccept,
    ];
}

impl fmt::Display for IntakeOutboxStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.pad(self.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("unknown intake outbox status: {0}")]
pub struct UnknownIntakeStatus(String);

impl FromStr for IntakeOutboxStatus {
    type Err = UnknownIntakeStatus;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pending" => Ok(Self::Pending),
            "claimed" => Ok(Self::Claimed),
            "accepted" => Ok(Self::Accepted),
            "spawned" => Ok(Self::Spawned),
            "dispatched" => Ok(Self::Dispatched),
            "unknown" => Ok(Self::Unknown),
            "done" => Ok(Self::Done),
            "failed_pre_accept" => Ok(Self::FailedPreAccept),
            "failed_post_accept" => Ok(Self::FailedPostAccept),
            unknown => Err(UnknownIntakeStatus(unknown.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::IntakeOutboxStatus;
    impl IntakeOutboxStatus {
        pub(crate) const fn is_open(self) -> bool {
            match self {
                Self::Pending
                | Self::Claimed
                | Self::Accepted
                | Self::Spawned
                | Self::Dispatched => true,
                Self::Unknown | Self::Done | Self::FailedPreAccept | Self::FailedPostAccept => {
                    false
                }
            }
        }
    }
}
