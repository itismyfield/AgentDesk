//! Restart reconcile of a Herdr-hosted session: the host's recover port reads the stored execution
//! on its exact pane and the row's state picks the verdict. It never writes, adopts or closes.
#![cfg_attr(not(test), allow(dead_code))]

use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    legacy_return::returned_pg, load_hosted_execution_pg,
};
use crate::services::session_host::HerdrExecutionMatch;
use crate::services::session_host::HerdrExecutionReader;
use crate::services::session_host::{HostKind, HostPresence, HostRecover, HostRecovery};
use crate::services::session_host::{HostSessionRef, SocketHerdrReader, herdr_endpoints, host_for};
use crate::services::tmux_common::host_marker::{HostKindMarker, read_host_kind_marker};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostReconcile {
    /// A found row with no hosted record keeps main's tmux path.
    Legacy,
    /// The stored Bound execution against what its pane runs now.
    Herdr(HerdrExecutionMatch),
    /// The same comparison for a launch that never reached Bound; nothing reconnects to it.
    Pending(HerdrExecutionMatch),
    /// A complete snapshot of the stored endpoint has no such pane; no other pane stands in.
    Missing,
    /// No row, a failed or conflicting read, an unreadable or retired record.
    Unresolved(String),
}

impl HostReconcile {
    /// Only a confirmed match lets input, an attach or a watcher take the pane.
    pub fn admits_reconnect(&self) -> bool {
        *self == Self::Herdr(HerdrExecutionMatch::Match)
    }
}

/// The found row's record against its exact pane; a missing, failed or conflicting read is
/// never legacy.
pub fn reconcile_hosted(lookup: &HostedLookup, reader: &dyn HerdrExecutionReader) -> HostReconcile {
    match lookup {
        HostedLookup::Found(found) => reconcile_record(&found.record, reader),
        other => HostReconcile::Unresolved(format!("{other:?}")),
    }
}

/// The record's state picks the verdict; its execution is read only through the recover port.
fn reconcile_record(record: &HostedRecord, reader: &dyn HerdrExecutionReader) -> HostReconcile {
    use HerdrExecutionMatch::{Match, Mismatch, Unknown};
    let record = match record {
        HostedRecord::Legacy => return HostReconcile::Legacy,
        HostedRecord::Known(record) => record,
        HostedRecord::Unknown(_) => {
            return HostReconcile::Unresolved("unreadable hosted record".to_string());
        }
    };
    let verdict = match record.state {
        HostedState::Bound => HostReconcile::Herdr,
        HostedState::Pending => HostReconcile::Pending,
        HostedState::Retired => {
            return HostReconcile::Unresolved("retired hosted record".to_string());
        }
    };
    match host_for(HostKind::Herdr).recover(HostRecover::herdr(record, reader)) {
        HostRecovery::SameExecution => verdict(Match),
        HostRecovery::Gone => HostReconcile::Missing,
        HostRecovery::Withheld(why) => verdict(Mismatch(why)),
        HostRecovery::Unknown(why) => verdict(Unknown(why)),
    }
}

/// Reads the session's row and reconciles it; the row is never written.
pub async fn reconcile_hosted_session_pg(
    pool: &PgPool,
    key: HostedLookupKey<'_>,
    reader: &(dyn HerdrExecutionReader + Sync),
) -> HostReconcile {
    let lookup = load_hosted_execution_pg(pool, key).await;
    reconcile_hosted(&lookup, reader)
}

/// Whether the name's `.host_kind` marker names a host other than tmux; an absent or
/// unreadable marker does not.
pub fn names_another_host(tmux_name: &str) -> bool {
    let marker = read_host_kind_marker(tmux_name);
    matches!(marker, HostKindMarker::Known(kind) if kind != HostKind::Tmux)
}

/// The hosted row of a Claude channel.
pub(in crate::services::discord) async fn claude_row(
    pool: &PgPool,
    discord_token_hash: &str,
    channel: u64,
) -> HostedLookup {
    let provider = "claude";
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash,
        channel_id: &channel.to_string(),
    };
    load_hosted_execution_pg(pool, HostedLookupKey::Canonical { provider, identity }).await
}

/// An earlier attempt's execution as read now; only `Ended` lets a start past its record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum EarlierExecution {
    Ended,
    /// It runs, or what was read does not say that it ended.
    Held,
    /// Its row is gone, and the session or the spawn nonce does not rule it out.
    RowGone,
}

/// Reads what attempt target `target` runs now, against its channel's row; nothing is written.
pub(in crate::services::discord) async fn earlier_execution(
    pool: &PgPool,
    lookup: &HostedLookup,
    target: &serde_json::Value,
) -> EarlierExecution {
    use crate::services::tui_prompt_dedupe::binding_context as binding;
    use EarlierExecution::{Ended, Held, RowGone};
    let text = |field: &str| target[field].as_str().unwrap_or_default().trim();
    let (owner, nonce) = (text("owner"), text("execution_nonce"));
    if owner.is_empty() || nonce.is_empty() {
        return Held;
    }
    match lookup {
        HostedLookup::Missing => {}
        HostedLookup::Found(row) => match &row.record {
            HostedRecord::Legacy => match returned_pg(pool, row, (owner, nonce)).await {
                Ok(true) => return Ended,
                Ok(false) if target["host"] != HostKind::Herdr.as_str() => {}
                Ok(false) | Err(_) => return Held,
            },
            HostedRecord::Known(stored) if stored.execution_nonce != nonce => {}
            HostedRecord::Known(stored) if stored.owner.logical_key == owner => {
                let ended = stored_ended(stored).await;
                // The same execution still runs but sits between turns: the earlier turn is over.
                if !ended && stored.state == HostedState::Bound && stored_idle(stored).await {
                    return Ended;
                }
                match (ended, stored.state) {
                    (true, HostedState::Retired) => return Ended,
                    (true, _) => {}
                    (false, _) => return Held,
                }
            }
            HostedRecord::Known(_) | HostedRecord::Unknown(_) => return Held,
        },
        HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => return Held,
    }
    let row_gone = *lookup == HostedLookup::Missing;
    let name = owner.to_owned();
    let read = move || host_for(HostKind::Tmux).presence(HostSessionRef::tmux(&name));
    let presence = tokio::task::spawn_blocking(read).await;
    let marker = binding::observe_spawn_nonce_marker(owner);
    let other = matches!(&marker, binding::SpawnNonceMarker::Known(marked) if marked != nonce);
    let unmarked = other || marker == binding::SpawnNonceMarker::Absent;
    match presence {
        Ok(HostPresence::Missing) if !row_gone || unmarked => Ended,
        Ok(HostPresence::Present) if !row_gone && other => Ended,
        _ if row_gone => RowGone,
        _ => Held,
    }
}

/// Whether the stored Bound execution still runs on its pane and Herdr reports that pane's agent
/// as between turns; read from Herdr's structured pane state only, never from the screen.
async fn stored_idle(stored: &HostedExecution) -> bool {
    let Some(reader) = SocketHerdrReader::of(stored) else {
        return false;
    };
    let record = HostedRecord::Known(stored.clone());
    let read = tokio::task::spawn_blocking(move || {
        reconcile_record(&record, &reader).admits_reconnect() && reader.agent_idle()
    });
    read.await.unwrap_or(false)
}

/// Whether the stored execution reads as over where it ran, its provider's process too. Endpoints
/// are taken on this thread, and only the socket and process reads leave it.
async fn stored_ended(stored: &HostedExecution) -> bool {
    use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end};
    if stored.state == HostedState::Retired {
        let probe = herdr_endpoints().retired_probe(stored);
        let read = tokio::task::spawn_blocking(|| probe.map(|probe| probe.observe()));
        return matches!(read.await, Ok(Some(Ok(_))));
    }
    let target = herdr_endpoints().target(stored);
    let Some((reader, target)) = SocketHerdrReader::of(stored).zip(target) else {
        return false;
    };
    let record = HostedRecord::Known(stored.clone());
    let read = tokio::task::spawn_blocking(move || reconcile_record(&record, &reader)).await;
    matches!(read, Ok(HostReconcile::Missing))
        && execution_end(target, stored.clone()).await == ExecutionEnd::Ended
}
