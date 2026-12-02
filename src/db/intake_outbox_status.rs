use std::fmt;
use std::str::FromStr;

/// Stable domain statuses for intake outbox rows.
///
/// VALIDATES:
/// - In test builds, the `[Self; 9]` type of [`Self::ALL`] checks its cardinality.
///
/// DOES NOT VALIDATE:
/// - The strong-enum `sqlx::Type` derive generates `Type`, `Encode`, and `Decode`
///   implementations, and `rename_all` determines their codec spelling.
///   Production writes bind this enum directly, and `IntakeOutboxRow` decodes
///   its status through SQLx. A pinned PostgreSQL test exercises every
///   variant's encode and decode and pins the raw spelling against
///   [`Self::as_str`].
///
/// LIMITS:
/// - No gate prevents replacing an exhaustive classification arm with `_ =>`;
///   preserving wildcard-free matches is a review convention.
/// - The migration-source test pins the CHECK domain while the PostgreSQL codec
///   test pins wire spelling. SQL string literals and direct writers outside
///   the typed coordinates remain possible, and typed rows do not replace the
///   database CHECK. SQLx decoding does not call [`Self::from_str`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum IntakeOutboxStatus {
    Pending,
    Claimed,
    Accepted,
    Spawned,
    Dispatched,
    Unknown,
    Done,
    FailedPreAccept,
    FailedPostAccept,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OperatorRetryClass {
    ForceTerminate,
    AlreadyTerminal,
    Refuse,
}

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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Accepted => "accepted",
            Self::Spawned => "spawned",
            Self::Dispatched => "dispatched",
            Self::Unknown => "unknown",
            Self::Done => "done",
            Self::FailedPreAccept => "failed_pre_accept",
            Self::FailedPostAccept => "failed_post_accept",
        }
    }

    pub(crate) const fn is_open(self) -> bool {
        match self {
            Self::Pending | Self::Claimed | Self::Accepted | Self::Spawned | Self::Dispatched => {
                true
            }
            Self::Unknown | Self::Done | Self::FailedPreAccept | Self::FailedPostAccept => false,
        }
    }

    pub(crate) const fn operator_retry(self) -> OperatorRetryClass {
        match self {
            Self::Accepted | Self::Spawned => OperatorRetryClass::ForceTerminate,
            Self::Unknown | Self::FailedPostAccept => OperatorRetryClass::AlreadyTerminal,
            Self::Pending
            | Self::Claimed
            | Self::Dispatched
            | Self::Done
            | Self::FailedPreAccept => OperatorRetryClass::Refuse,
        }
    }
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
