use std::collections::BTreeSet;

use serde::Serialize;

use super::approval_store::{ApprovalStore, Loaded};
use super::projection::Projection;
use super::{BootSessionHosts, ChannelEndpoint};
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub reason: &'static str,
    pub channels: Vec<u64>,
    pub blockers: Vec<String>,
    pub action: String,
}

pub struct HostsBootSelection {
    hosts: BootSessionHosts,
    candidate: BootSessionHosts,
    diagnostic: Option<Diagnostic>,
    admission_stopped: bool,
}

impl HostsBootSelection {
    pub fn hosts(&self) -> &BootSessionHosts {
        &self.hosts
    }

    fn new(mut hosts: BootSessionHosts, candidate: &BootSessionHosts) -> Self {
        hosts.held = candidate.held.clone();
        Self {
            hosts,
            candidate: candidate.clone(),
            diagnostic: None,
            admission_stopped: false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn into_parts_for_test(self) -> (BootSessionHosts, super::BootMigration) {
        self.into_parts()
    }

    pub(crate) fn into_parts(self) -> (BootSessionHosts, super::BootMigration) {
        (
            self.hosts,
            super::BootMigration {
                candidate: self.candidate,
                diagnostic: self.diagnostic,
                admission_stopped: self.admission_stopped,
            },
        )
    }

    fn diagnose(
        mut self,
        reason: &'static str,
        channels: &BTreeSet<u64>,
        blockers: Vec<String>,
    ) -> Self {
        self.diagnostic = Some(Diagnostic {
            reason,
            channels: channels.iter().copied().collect(),
            blockers,
            action: String::new(),
        });
        self
    }
}

pub struct MigrationRow {
    pub id: i64,
    pub channel: u64,
    pub record: HostedRecord,
}

pub trait RowSource {
    fn available(&self) -> bool {
        true
    }
    async fn rows(
        &self,
        channels: &BTreeSet<u64>,
        moved: &[ChannelEndpoint],
    ) -> Result<Vec<MigrationRow>, String>;
}

fn affected(old: &BootSessionHosts, new: &BootSessionHosts) -> BTreeSet<u64> {
    old.cores
        .keys()
        .chain(new.cores.keys())
        .copied()
        .filter(|id| old.cores.get(id) != new.cores.get(id) || old.local_node != new.local_node)
        .collect()
}

fn moved_cores(old: &BootSessionHosts, new: &BootSessionHosts) -> Vec<ChannelEndpoint> {
    let now: Vec<_> = new.config.core_endpoints().collect();
    let kept = |core: &ChannelEndpoint| old.local_node == new.local_node && now.contains(core);
    let old = old.config.core_endpoints();
    old.filter(|core| !kept(core)).collect()
}

fn runs_on(row: &MigrationRow, core: &ChannelEndpoint) -> bool {
    let HostedRecord::Known(record) = &row.record else {
        return false;
    };
    let (host, key) = (core.host.as_str(), &core.key);
    match (&record.location, &record.launch) {
        (Some(at), _) => {
            at.host == host
                && at.endpoint_config_key == *key
                && at.execution_node == core.execution_node
        }
        (None, Some(launch)) => launch.host == host && launch.endpoint_config_key == *key,
        (None, None) => false,
    }
}

fn retain_live_assignments(
    partial: &mut BootSessionHosts,
    approved: &BootSessionHosts,
    blocking: &[&MigrationRow],
    held: &BTreeSet<u64>,
    moved: &[ChannelEndpoint],
) {
    partial.local_node = approved.local_node.clone();
    for old in moved {
        if !blocking
            .iter()
            .any(|row| match approved.cores.get(&row.channel) {
                Some(assigned) => assigned == old || runs_on(row, old),
                None => !partial.cores.contains_key(&row.channel) && runs_on(row, old),
            })
        {
            continue;
        }
        let section = partial.config.core_mut(old.host).unwrap();
        section
            .endpoints
            .retain(|_, e| e.execution_node.trim() != old.execution_node);
        section.endpoints.insert(
            old.key.clone(),
            super::CoreConfig {
                execution_node: old.execution_node.clone(),
                socket_path: old.socket_path.clone(),
            },
        );
    }
    let available: Vec<_> = partial.config.core_endpoints().collect();
    partial
        .cores
        .retain(|id, core| !held.contains(id) && available.contains(core));
    for (id, old) in &approved.cores {
        if available.contains(old) {
            partial.cores.entry(*id).or_insert_with(|| old.clone());
        }
    }
    partial.config = Projection::of(partial).hosts;
}

fn blocks(row: &MigrationRow) -> bool {
    match &row.record {
        HostedRecord::Legacy => false,
        HostedRecord::Unknown(_) => true,
        HostedRecord::Known(record) => record.state != HostedState::Retired,
    }
}

pub async fn select_for_boot<S: ApprovalStore, R: RowSource>(
    candidate: BootSessionHosts,
    store: &S,
    rows: &R,
) -> HostsBootSelection {
    select(candidate, store, rows, false).await
}

pub async fn select<S: ApprovalStore, R: RowSource>(
    candidate: BootSessionHosts,
    store: &S,
    rows: &R,
    read_only: bool,
) -> HostsBootSelection {
    let mut selected = select_projection(candidate, store, rows, read_only).await;
    if let Some(diagnostic) = &mut selected.diagnostic {
        diagnostic.action = store.recovery_action(diagnostic.reason, selected.admission_stopped);
    }
    selected
}

async fn select_projection<S: ApprovalStore, R: RowSource>(
    candidate: BootSessionHosts,
    store: &S,
    rows: &R,
    read_only: bool,
) -> HostsBootSelection {
    const UNVERIFIED: &str = "session_hosts_migration_unverified";
    const NOT_DURABLE: &str = "approval_snapshot_not_durable";
    let (approved, warning) =
        match store.load() {
            Loaded::Missing => {
                let selection = HostsBootSelection::new(candidate.clone(), &candidate);
                if !read_only && let Err(error) = store.save(&candidate) {
                    return selection.diagnose(NOT_DURABLE, &BTreeSet::new(), vec![error]);
                }
                return if rows.available() {
                    selection
                } else {
                    selection.diagnose(
                        UNVERIFIED,
                        &BTreeSet::new(),
                        vec!["postgres pool unavailable".into()],
                    )
                };
            }
            Loaded::Unavailable(reason) => {
                let mut selection = HostsBootSelection::new(candidate.clone(), &candidate)
                    .diagnose(reason, &BTreeSet::new(), vec![]);
                selection.admission_stopped = true;
                return selection;
            }
            Loaded::Known(approved, warning) => (approved, warning),
        };
    let unchanged = Projection::of(&approved) == Projection::of(&candidate);
    let changes = affected(&approved, &candidate);
    let applied = if unchanged { &candidate } else { &approved };
    let mut selection = HostsBootSelection::new(applied.clone(), &candidate);
    let recovering = warning == Some(NOT_DURABLE);
    if let Some(reason) = warning.filter(|_| !recovering) {
        return selection.diagnose(reason, &changes, vec![]);
    }
    if unchanged && !recovering {
        return selection;
    }
    if read_only {
        return selection.diagnose(
            warning.unwrap_or("session_hosts_migration_pending"),
            &changes,
            vec![],
        );
    }
    let moved = moved_cores(&approved, &candidate);
    let mut next = candidate;
    if !changes.is_empty() || !moved.is_empty() {
        let live = match rows.rows(&changes, &moved).await {
            Ok(live) => live,
            Err(error) => {
                return selection.diagnose(UNVERIFIED, &changes, vec![error]);
            }
        };
        let needs_move = |row: &MigrationRow| {
            let id = row.channel;
            match (
                approved.core_endpoint(id),
                next.core_endpoint(id),
                &row.record,
            ) {
                (None, Some(core), HostedRecord::Known(r)) => r
                    .location
                    .as_ref()
                    .is_none_or(|at| !at.on_endpoint(core.location_fields())),
                _ => changes.contains(&id),
            }
        };
        let blocking: Vec<_> = (live.iter())
            .filter(|row| needs_move(row) || moved.iter().any(|core| runs_on(row, core)))
            .filter(|row| blocks(row))
            .collect();
        if !blocking.is_empty() {
            let blockers = (blocking.iter())
                .map(|row| format!("channel {} row {}", row.channel, row.id))
                .collect();
            let held = blocking.iter().map(|row| row.channel).collect();
            retain_live_assignments(&mut next, &approved, &blocking, &held, &moved);
            selection = selection.diagnose("session_hosts_migration_refused", &held, blockers);
            if next.cores == approved.cores {
                return selection;
            }
        }
    }
    if let Err(error) = store.save(&next) {
        return selection.diagnose(NOT_DURABLE, &changes, vec![error]);
    }
    selection.hosts = next;
    selection
}

#[cfg(all(test, unix))]
#[path = "migration_tests.rs"]
mod tests;
