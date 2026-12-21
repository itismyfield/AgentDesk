#![cfg(unix)]

use crate::db::intake_outbox::IntakeOutboxRow;

/// Owned evidence issued inside the worker scope and consumed before effects.
pub struct BeforeEffects(IntakeOutboxRow);

impl BeforeEffects {
    pub fn row(&self) -> &IntakeOutboxRow {
        &self.0
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(row: &IntakeOutboxRow) -> Self {
        Self(row.clone())
    }
}

mod issuer {
    use super::{BeforeEffects, IntakeOutboxRow};

    impl BeforeEffects {
        pub(crate) fn issue(
            key: crate::services::cluster::intake_worker::WorkerScopeKey,
            row: &IntakeOutboxRow,
        ) -> Self {
            let crate::services::cluster::intake_worker::WorkerScopeKey { .. } = key;
            let mut spawned = row.clone();
            spawned.status = crate::db::intake_outbox_status::IntakeOutboxStatus::Spawned;
            Self(spawned)
        }
    }
}
