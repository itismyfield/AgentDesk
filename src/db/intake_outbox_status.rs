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
    use super::{IntakeOutboxStatus, UnknownIntakeStatus};
    use crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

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

    fn repo_source(path: &str) -> String {
        std::fs::read_to_string(PathBuf::from(crate::runtime_layout::REPO_ROOT).join(path))
            .unwrap_or_else(|error| panic!("read {path}: {error}"))
    }

    fn quoted_sql_values(sql_list: &str) -> BTreeSet<&str> {
        sql_list
            .split(',')
            .map(|value| value.trim().trim_matches('\''))
            .filter(|value| !value.is_empty())
            .collect()
    }

    #[test]
    fn open_classification_matches_shared_sql_list() {
        let classified: BTreeSet<_> = IntakeOutboxStatus::ALL
            .into_iter()
            .filter(|status| status.is_open())
            .map(IntakeOutboxStatus::as_str)
            .collect();
        assert_eq!(
            classified,
            quoted_sql_values(INTAKE_OUTBOX_OPEN_STATUSES_SQL)
        );
    }

    #[test]
    fn all_exactly_matches_migration_status_check() {
        let migration = repo_source("migrations/postgres/0107_intake_outbox_dispatched_clock.sql");
        let check_values = migration
            .split_once("ADD CONSTRAINT intake_outbox_status_check CHECK (status IN (")
            .expect("migration must add intake_outbox_status_check")
            .1
            .split_once(")) NOT VALID;")
            .expect("status CHECK must remain NOT VALID")
            .0;
        let all: BTreeSet<_> = IntakeOutboxStatus::ALL
            .map(IntakeOutboxStatus::as_str)
            .into_iter()
            .collect();
        assert_eq!(all, quoted_sql_values(check_values));
    }

    #[test]
    fn status_strings_round_trip() {
        for status in IntakeOutboxStatus::ALL {
            assert_eq!(status.as_str().parse(), Ok(status));
            assert_eq!(format!("{status:>20}"), format!("{:>20}", status.as_str()));
        }
    }

    #[test]
    fn unknown_status_preserves_rejected_spelling() {
        let unknown = "waiting_for_operator";
        assert_eq!(
            unknown.parse::<IntakeOutboxStatus>(),
            Err(UnknownIntakeStatus(unknown.to_owned()))
        );
    }
}
