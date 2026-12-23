//! Exact owner evidence fills empty slots and prevents conflicting claims from proving absence.
use std::collections::BTreeMap;
use std::sync::Arc;

use super::routine_owner::{self, ReceiptRuntime, RoutineEvidence};
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerEvidence {
    names: Vec<String>,
    pub routines: Result<RoutineEvidence, String>,
}

impl OwnerEvidence {
    pub async fn collect(
        names: &[String],
        pool: &sqlx::PgPool,
        entries: &[(String, Arc<SharedData>)],
        thread: u64,
    ) -> Result<Self, String> {
        let runtimes: Result<Vec<_>, String> = entries
            .iter()
            .map(|(registered, shared)| {
                let provider = ProviderKind::from_str(registered)
                    .filter(ProviderKind::is_supported)
                    .filter(|provider| *provider == shared.provider)
                    .ok_or_else(|| "registered runtime provider identity unavailable".to_owned())?;
                Ok(ReceiptRuntime {
                    provider,
                    token_hash: shared.token_hash.clone(),
                })
            })
            .collect();
        let routines = match runtimes {
            Ok(runtimes) => {
                routine_owner::routine_turn_evidence(pool, &runtimes, names, thread).await
            }
            Err(error) => Err(error),
        };
        Ok(Self {
            names: names.to_vec(),
            routines,
        })
    }

    pub fn effective_owners(&self, target: u64) -> BTreeMap<String, Option<u64>> {
        self.names
            .iter()
            .map(|name| (name.clone(), self.foreign_owner(name, target)))
            .collect()
    }

    fn foreign_owner(&self, name: &str, target: u64) -> Option<u64> {
        let routines = self.routines.as_ref().ok()?;
        if routines.self_claim(name, target) {
            return Some(target);
        }
        let mut recorded = routines
            .for_name(name)
            .filter(|proof| !proof.rows.is_empty());
        let receipt = recorded.next()?;
        if recorded.next().is_some() || receipt.invalid() {
            return None;
        }
        receipt.channels().first().copied()
    }
}
