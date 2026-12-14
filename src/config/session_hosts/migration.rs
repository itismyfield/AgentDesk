//! Chooses registry state before installation; migration failures never become boot errors.

use std::collections::BTreeSet;

mod consent_holds;
pub use consent_holds::ConsentHolds;

use serde::Serialize;
use sqlx::{PgPool, Row};

use super::approval_store::{ApprovalStore, Loaded};
use super::projection::Projection;
use super::{BootSessionHosts, ChannelEndpoint, EndpointMode};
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

    pub fn check_installable(&self) -> anyhow::Result<()> {
        let retired = self.hosts.retired_endpoints();
        anyhow::ensure!(
            retired.is_empty(),
            "legacy_dedicated endpoint installation refused: {}; {}",
            retired.join(", "),
            self.diagnostic
                .as_ref()
                .map_or("legacy_dedicated_retired", |notice| notice.reason)
        );
        Ok(())
    }

    fn reject_retired_candidate(self, reason: Option<&'static str>, retired: Vec<String>) -> Self {
        self.diagnose(
            reason.unwrap_or("legacy_dedicated_retired"),
            &BTreeSet::new(),
            retired
                .into_iter()
                .map(|key| format!("retired endpoint {key}"))
                .collect(),
        )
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
    async fn rows(&self, channels: &BTreeSet<u64>) -> Result<Vec<MigrationRow>, String>;
}

pub trait HoldSource {
    const INTRODUCED: bool;
    async fn unresolved(&self, channels: &BTreeSet<u64>) -> Result<Vec<u64>, String>;
    /// Held channels for this move; only a return reserved for `candidate` lets its input pass.
    async fn blocking(
        &self,
        channels: &BTreeSet<u64>,
        _candidate: &BootSessionHosts,
    ) -> Result<Vec<u64>, String> {
        self.unresolved(channels).await
    }
    /// Runs after `approved` is durable: the returns reserved for it are now adopted.
    async fn adopted(
        &self,
        _approved: &BootSessionHosts,
        _channels: &BTreeSet<u64>,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Names one channel's endpoint binding; a returned input is reserved for exactly this value.
#[cfg(unix)]
pub fn binding_digest(hosts: &BootSessionHosts, channel: u64) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mapped = hosts.herdr_endpoint(channel)?;
    let mode = hosts.config.herdr.endpoints.get(&mapped.key)?.mode;
    let bound = (
        channel,
        &mapped.key,
        &mapped.execution_node,
        &mapped.socket_path,
        &mapped.herdr_home,
        &mapped.herdr_session,
        mode,
    );
    Some(Sha256::digest(serde_json::to_vec(&bound).ok()?).into())
}

/// The installed binding can settle returned inputs only while its approval is durable.
#[cfg(unix)]
pub fn approved_binding_digest(channel: u64) -> Option<[u8; 32]> {
    super::with_boot_migration(|metadata| {
        let metadata = metadata?;
        if metadata.admission_stopped()
            || metadata.migration().is_some_and(|migration| {
                !matches!(
                    migration.reason,
                    "session_hosts_migration_refused"
                        | "session_hosts_migration_unverified"
                        | "legacy_dedicated_retired"
                )
            })
        {
            return None;
        }
        super::with_boot(|boot| binding_digest(boot?, channel))
    })
}

pub struct NoHoldStore;
const HOLDS_NOT_INTRODUCED: &[u64] = &[];
impl HoldSource for NoHoldStore {
    const INTRODUCED: bool = false;
    async fn unresolved(&self, _: &BTreeSet<u64>) -> Result<Vec<u64>, String> {
        Ok(HOLDS_NOT_INTRODUCED.to_vec())
    }
}

pub struct PgRows<'a>(pub Option<&'a PgPool>);
impl RowSource for PgRows<'_> {
    fn available(&self) -> bool {
        self.0.is_some()
    }
    async fn rows(&self, channels: &BTreeSet<u64>) -> Result<Vec<MigrationRow>, String> {
        let pool = self.0.ok_or("postgres pool unavailable")?;
        let ids: Vec<String> = channels.iter().map(u64::to_string).collect();
        let rows = sqlx::query("SELECT id, provider, identity_kind, discord_token_hash, channel_id, hosted_execution FROM sessions WHERE channel_id = ANY($1) ORDER BY id")
            .bind(ids).fetch_all(pool).await.map_err(|e| e.to_string())?;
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
    old.channels
        .keys()
        .chain(new.channels.keys())
        .copied()
        .filter(|id| {
            old.channels.get(id) != new.channels.get(id)
                || old
                    .channels
                    .get(id)
                    .and_then(|ep| old.config.herdr.endpoints.get(&ep.key))
                    != new
                        .channels
                        .get(id)
                        .and_then(|ep| new.config.herdr.endpoints.get(&ep.key))
                || old.local_node != new.local_node
        })
        .collect()
}

fn blocks(row: &MigrationRow, old: &BootSessionHosts, new: &BootSessionHosts) -> bool {
    match &row.record {
        HostedRecord::Legacy => false,
        HostedRecord::Unknown(_) => true,
        HostedRecord::Known(record) if record.state == HostedState::Retired => false,
        HostedRecord::Known(record) => {
            let Some(location) = &record.location else {
                return true;
            };
            // A remote user_default socket stays logical, so the row's remote path cannot match it.
            let locator_matches = |boot: &BootSessionHosts, ep: &ChannelEndpoint| {
                let logical = ep.socket_path.as_os_str().is_empty()
                    && boot
                        .local_node()
                        .is_some_and(|node| node != ep.execution_node)
                    && boot
                        .config
                        .herdr
                        .endpoints
                        .get(&ep.key)
                        .is_some_and(|config| config.mode == EndpointMode::UserDefault);
                location.execution_node == ep.execution_node
                    && location.endpoint_config_key == ep.key
                    && (logical || location.socket_addr == ep.socket_path.to_string_lossy())
                    && location.named_session == ep.herdr_session
            };
            let Some(endpoint) = new.channels.get(&row.channel) else {
                // Only the mapping of a Bound local Claude execution may go: its first turn ends
                // that execution and resumes its session on tmux, on the endpoint kept as it was.
                let kept = old.channels.get(&row.channel).is_some_and(|approved| {
                    let was = old.config.herdr.endpoints.get(&approved.key);
                    let now = new.config.herdr.endpoints.get(&approved.key);
                    locator_matches(old, approved) && was.is_some() && was == now
                });
                let local = new.local_node.as_deref() == Some(location.execution_node.as_str());
                let claude = record.owner.provider == "claude";
                let bound = record.state == HostedState::Bound;
                return !(kept && local && claude && bound && old.local_node == new.local_node);
            };
            if old.local_node != new.local_node || !locator_matches(new, endpoint) {
                return true;
            }
            // A mirror can first approve a mapping for an execution already bound elsewhere.
            let remote = new
                .local_node()
                .is_some_and(|node| node != location.execution_node);
            if remote
                && record.state == HostedState::Bound
                && !old.channels.contains_key(&row.channel)
            {
                return false;
            }
            let source = |boot: &BootSessionHosts| {
                boot.channels
                    .get(&row.channel)
                    .and_then(|ep| boot.config.herdr.endpoints.get(&ep.key))
                    .map(|ep| (ep.mode, ep.herdr_home.clone()))
            };
            source(old) != source(new)
        }
    }
}

pub async fn select_for_boot<S: ApprovalStore, R: RowSource>(
    candidate: BootSessionHosts,
    store: &S,
    rows: &R,
) -> HostsBootSelection {
    select(candidate, store, rows, &ConsentHolds, false).await
}

pub async fn select<S: ApprovalStore, R: RowSource, H: HoldSource>(
    candidate: BootSessionHosts,
    store: &S,
    rows: &R,
    holds: &H,
    read_only: bool,
) -> HostsBootSelection {
    let mut selected = select_projection(candidate, store, rows, holds, read_only).await;
    if let Some(diagnostic) = &mut selected.diagnostic {
        diagnostic.action = if diagnostic.reason == "legacy_dedicated_retired" {
            "Remove retired legacy_dedicated endpoints from the candidate and restart with supported endpoints. Preserve the existing approval and custody records.".into()
        } else {
            store.recovery_action(diagnostic.reason, selected.admission_stopped)
        };
    }
    selected
}

async fn select_projection<S: ApprovalStore, R: RowSource, H: HoldSource>(
    candidate: BootSessionHosts,
    store: &S,
    rows: &R,
    holds: &H,
    read_only: bool,
) -> HostsBootSelection {
    let loaded = store.load();
    let retired = candidate.retired_endpoints();
    let (approved, warning) =
        match loaded {
            Loaded::Missing => {
                let selection = HostsBootSelection::new(candidate.clone(), &candidate);
                if !retired.is_empty() {
                    return selection.reject_retired_candidate(None, retired);
                }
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
    if !retired.is_empty() {
        return HostsBootSelection::new(approved, &candidate)
            .reject_retired_candidate(warning, retired);
    }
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
    let selection = HostsBootSelection::new(applied, &candidate);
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
    let hold_changes = consent_holds::affected_user_default(&approved, &candidate, &changes);
    let consult = H::INTRODUCED && !hold_changes.is_empty();
    if !changes.is_empty() {
        if !rows.available() {
            return selection.diagnose(
                "session_hosts_migration_unverified",
                &changes,
                vec!["postgres pool unavailable".into()],
            );
        }
        let live = match rows.rows(&changes).await {
            Ok(live) => live,
            Err(error) => {
                return selection.diagnose(
                    "session_hosts_migration_unverified",
                    &changes,
                    vec![error],
                );
            }
        };
        let held = if consult {
            holds.blocking(&hold_changes, &candidate).await
        } else {
            Ok(HOLDS_NOT_INTRODUCED.to_vec())
        };
        let held = match held {
            Ok(held) => held,
            Err(error) => {
                return selection.diagnose(
                    "session_hosts_migration_unverified",
                    &changes,
                    vec![error],
                );
            }
        };
        let mut blockers: Vec<String> = live
            .iter()
            .filter(|row| changes.contains(&row.channel) && blocks(row, &approved, &candidate))
            .map(|row| format!("channel {} row {}", row.channel, row.id))
            .collect();
        blockers.extend(
            held.into_iter()
                .filter(|id| changes.contains(id))
                .map(|id| format!("channel {id} unresolved hold")),
        );
        if !blockers.is_empty() {
            return selection.diagnose("session_hosts_migration_refused", &changes, blockers);
        }
    }
    if let Err(error) = store.save(&candidate) {
        return selection.diagnose("approval_snapshot_not_durable", &changes, vec![error]);
    }
    // A missed record stays provable while this approval stands; the return command re-checks it.
    if consult && let Err(error) = holds.adopted(&candidate, &hold_changes).await {
        tracing::warn!(%error, "returned consent inputs keep their reservation after approval");
    }
    HostsBootSelection::new(candidate.clone(), &candidate)
}

#[cfg(all(test, unix))]
#[path = "migration_tests.rs"]
mod tests;
