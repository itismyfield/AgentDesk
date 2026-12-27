use std::collections::BTreeSet;

use serde::Serialize;
use sqlx::{PgPool, Row};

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

    fn new(hosts: BootSessionHosts, candidate: &BootSessionHosts) -> Self {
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

pub struct PgRows<'a>(pub Option<&'a PgPool>);
impl RowSource for PgRows<'_> {
    fn available(&self) -> bool {
        self.0.is_some()
    }
    async fn rows(
        &self,
        channels: &BTreeSet<u64>,
        moved: &[ChannelEndpoint],
    ) -> Result<Vec<MigrationRow>, String> {
        let pool = self.0.ok_or("postgres pool unavailable")?;
        let ids: Vec<String> = channels.iter().map(u64::to_string).collect();
        let hosts: Vec<_> = moved.iter().map(|core| core.host.as_str()).collect();
        let rows = sqlx::query("SELECT id, provider, identity_kind, discord_token_hash, channel_id, hosted_execution FROM sessions WHERE channel_id = ANY($1) OR COALESCE(hosted_execution#>>'{location,host}', hosted_execution#>>'{launch,host}') = ANY($2) ORDER BY id")
            .bind(ids).bind(hosts).fetch_all(pool).await.map_err(|e| e.to_string())?;
        rows.into_iter()
            .map(|row| {
                let channel: String = row.try_get("channel_id").map_err(|e| e.to_string())?;
                let raw: Option<serde_json::Value> =
                    row.try_get("hosted_execution").map_err(|e| e.to_string())?;
                let mut record = HostedRecord::decode(raw.as_ref());
                if let HostedRecord::Known(known) = &record {
                    let mut mismatch = false;
                    for (column, expected) in [
                        ("provider", known.owner.provider.as_str()),
                        ("identity_kind", "discord_channel"),
                        (
                            "discord_token_hash",
                            known.owner.discord_token_hash.as_str(),
                        ),
                        ("channel_id", known.owner.channel_id.as_str()),
                    ] {
                        let value: Option<String> =
                            row.try_get(column).map_err(|e| e.to_string())?;
                        if value.as_deref() != Some(expected) {
                            mismatch = true;
                            break;
                        }
                    }
                    if mismatch {
                        record = HostedRecord::Unknown(raw.clone().unwrap_or_default());
                    }
                }
                Ok(MigrationRow {
                    id: row.try_get("id").map_err(|e| e.to_string())?,
                    channel: channel.parse::<u64>().map_err(|e| e.to_string())?,
                    record,
                })
            })
            .collect()
    }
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

fn runs_on(row: &MigrationRow, moved: &[ChannelEndpoint]) -> bool {
    let HostedRecord::Known(record) = &row.record else {
        return false;
    };
    moved.iter().any(|core| {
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
    })
}

fn unblocked_assignments(
    approved: &BootSessionHosts,
    candidate: &BootSessionHosts,
    blocking: &[&MigrationRow],
    held: &BTreeSet<u64>,
    moved: &[ChannelEndpoint],
) -> BootSessionHosts {
    let mut partial = candidate.clone();
    partial.local_node = approved.local_node.clone();
    for old in moved {
        if !blocking.iter().any(|row| {
            approved.cores.get(&row.channel) == Some(old) || runs_on(row, std::slice::from_ref(old))
        }) {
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
    partial.config = Projection::of(&partial).hosts;
    partial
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
    let loaded = store.load();
    let (approved, warning) =
        match loaded {
            Loaded::Missing => {
                let selection = HostsBootSelection::new(candidate.clone(), &candidate);
                if !read_only {
                    if let Err(error) = store.save(&candidate) {
                        return selection.diagnose(
                            "approval_snapshot_not_durable",
                            &BTreeSet::new(),
                            vec![error],
                        );
                    }
                }
                return if rows.available() {
                    selection
                } else {
                    selection.diagnose(
                        "session_hosts_migration_unverified",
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
    let changes = if unchanged {
        BTreeSet::new()
    } else {
        affected(&approved, &candidate)
    };
    let applied = if unchanged {
        candidate.clone()
    } else {
        approved.clone()
    };
    let mut selection = HostsBootSelection::new(applied, &candidate);
    let recovering = warning == Some("approval_snapshot_not_durable");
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
        if !rows.available() {
            return selection.diagnose(
                "session_hosts_migration_unverified",
                &changes,
                vec!["postgres pool unavailable".into()],
            );
        }
        let live = match rows.rows(&changes, &moved).await {
            Ok(live) => live,
            Err(error) => {
                return selection.diagnose(
                    "session_hosts_migration_unverified",
                    &changes,
                    vec![error],
                );
            }
        };
        let needs_move = |row: &MigrationRow| {
            let id = &row.channel;
            if !approved.cores.contains_key(id)
                && let Some(core) = next.cores.get(id)
                && let HostedRecord::Known(record) = &row.record
                && let Some(at) = &record.location
            {
                return !at.on_endpoint(core);
            }
            changes.contains(id)
        };
        let blocking: Vec<_> = (live.iter())
            .filter(|row| needs_move(row) || runs_on(row, &moved))
            .filter(|row| blocks(row))
            .collect();
        if !blocking.is_empty() {
            let blockers = (blocking.iter())
                .map(|row| format!("channel {} row {}", row.channel, row.id))
                .collect();
            let held = blocking.iter().map(|row| row.channel).collect();
            next = unblocked_assignments(&approved, &next, &blocking, &held, &moved);
            selection = selection.diagnose("session_hosts_migration_refused", &held, blockers);
            if next.cores == approved.cores {
                return selection;
            }
        }
    }
    if let Err(error) = store.save(&next) {
        return selection.diagnose("approval_snapshot_not_durable", &changes, vec![error]);
    }
    selection.hosts = next;
    selection
}

#[cfg(all(test, unix))]
#[path = "migration_tests.rs"]
mod tests;
