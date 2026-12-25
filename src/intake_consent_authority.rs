#![cfg(unix)]

use crate::db::intake_outbox::IntakeOutboxRow;

pub struct BeforeEffects(IntakeOutboxRow);

impl BeforeEffects {
    pub fn row(&self) -> &IntakeOutboxRow {
        &self.0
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
