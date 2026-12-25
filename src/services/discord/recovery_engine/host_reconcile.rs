#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeMap;

use sqlx::PgPool;

use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, HostedObservation, HostedRecord, HostedState,
    load_hosted_execution_pg,
};
use crate::services::session_host::{HostRecovery, recover};
use crate::services::tui_prompt_dedupe::binding_events::{BindingTarget, latest_logged_read};
use crate::services::{session_host::HerdrExecutionMatch, session_host::HerdrExecutionReader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostReconcile {
    NotHosted,
    Herdr(HerdrExecutionMatch),
    Pending(HerdrExecutionMatch),
    Missing,
    Unresolved(String),
}

impl HostReconcile {
    pub fn admits_reconnect(&self) -> bool {
        *self == Self::Herdr(HerdrExecutionMatch::Match)
    }
}

pub fn reconcile_hosted(lookup: &HostedLookup, reader: &dyn HerdrExecutionReader) -> HostReconcile {
    match lookup {
        HostedLookup::Found(found) => reconcile_record(&found.record, reader),
        other => HostReconcile::Unresolved(format!("{other:?}")),
    }
}

fn reconcile_record(record: &HostedRecord, reader: &dyn HerdrExecutionReader) -> HostReconcile {
    use HerdrExecutionMatch::{Match, Mismatch, Unknown};
    let record = match record {
        HostedRecord::Legacy => return HostReconcile::NotHosted,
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
    match recover(record, reader) {
        HostRecovery::SameExecution => verdict(Match),
        HostRecovery::Gone => HostReconcile::Missing,
        HostRecovery::Withheld(why) => verdict(Mismatch(why)),
        HostRecovery::Unknown(why) => verdict(Unknown(why)),
    }
}

pub async fn reconcile_hosted_session_pg(
    pool: &PgPool,
    key: HostedLookupKey<'_>,
    reader: &(dyn HerdrExecutionReader + Sync),
) -> HostReconcile {
    let lookup = load_hosted_execution_pg(pool, key).await;
    reconcile_hosted(&lookup, reader)
}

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

fn reconnect_keys(row: &HostedObservation) -> Vec<String> {
    let HostedRecord::Known(record) = &row.record else {
        return Vec::new();
    };
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    let pane = record.location.as_ref();
    let logical = owner.logical_key.trim();
    let mut keys = vec![format!("logical {logical}"), format!("execution {nonce}")];
    keys.extend(pane.map(|pane| format!("pane {} {}", pane.socket_addr, pane.pane_id)));
    if let Ok(channel) = owner.channel_id.parse::<u64>() {
        keys.push(format!("channel {channel}"));
        if let Ok(Some(event)) = latest_logged_read(channel, &owner.logical_key)
            && event.execution_nonce.as_ref() == Some(nonce)
            && let BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } =
                event.new
        {
            keys.push(format!("session {}", source.session_id.trim()));
        }
    }
    keys
}

pub fn reconnect_batches(
    rows: &[&HostedObservation],
    run: &(impl Fn(&&HostedObservation) + Sync),
) -> bool {
    let keys: Vec<_> = rows.iter().map(|row| reconnect_keys(row)).collect();
    let mut uses = BTreeMap::new();
    for key in keys.iter().flatten() {
        *uses.entry(key).or_insert(0) += 1;
    }
    let alone = |(row, keys): &(&&HostedObservation, &Vec<String>)| {
        matches!(&row.record, HostedRecord::Known(record) if record.state == HostedState::Bound)
            && keys.len() == 5
            && keys.iter().all(|key| uses[key] == 1)
    };
    let keyed: Vec<_> = rows.iter().zip(&keys).collect();
    let batches = keyed
        .chunks(8)
        .flat_map(|batch| batch.chunks(if batch.iter().all(alone) { 8 } else { 1 }));
    batches.fold(true, |ok, batch| {
        std::thread::scope(|scope| {
            let jobs: Vec<_> = batch
                .iter()
                .map(|&(row, _)| scope.spawn(move || run(row)))
                .collect();
            jobs.into_iter()
                .fold(ok, |ok, job| job.join().is_ok() && ok)
        })
    })
}
