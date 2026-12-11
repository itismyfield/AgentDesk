//! Exact registered-runtime receipts; an invalid historical row never proves foreign ownership.
use std::collections::{BTreeMap, BTreeSet};

use crate::services::discord::adk_session;
use crate::services::provider::{ProviderKind, parse_provider_and_channel_from_tmux_name};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReceiptRuntime {
    pub provider: ProviderKind,
    pub token_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptRow {
    pub id: String,
    pub turn_id: Option<String>,
    pub channel_id: Option<String>,
}

impl ReceiptRow {
    fn started_channel(&self) -> Option<u64> {
        self.turn_id
            .as_ref()
            .filter(|turn| !turn.trim().is_empty())?;
        self.channel_id.as_ref()?.parse().ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyReceipts {
    pub name: String,
    pub rows: Vec<ReceiptRow>,
}

impl KeyReceipts {
    pub(super) fn channels(&self) -> BTreeSet<u64> {
        self.rows
            .iter()
            .filter_map(ReceiptRow::started_channel)
            .collect()
    }

    pub(super) fn invalid(&self) -> bool {
        self.rows.iter().any(|row| row.started_channel().is_none())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutineEvidence {
    /// Empty row vectors preserve that an exact registered key was queried and had no receipt.
    pub keys: BTreeMap<String, KeyReceipts>,
    pub thread: ThreadRuns,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadRuns {
    #[default]
    None,
    Settled,
    Running,
}

impl RoutineEvidence {
    pub(super) fn for_name<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a KeyReceipts> {
        self.keys.values().filter(move |proof| proof.name == name)
    }

    pub(super) fn self_claim(&self, name: &str, target: u64) -> bool {
        self.for_name(name)
            .any(|proof| proof.channels().contains(&target))
    }
}

pub(super) async fn routine_turn_evidence(
    pool: &sqlx::PgPool,
    runtimes: &[ReceiptRuntime],
    names: &[String],
    thread: u64,
) -> Result<RoutineEvidence, String> {
    let mut keys = BTreeMap::new();
    for name in names {
        let Some((provider, _)) = parse_provider_and_channel_from_tmux_name(name) else {
            continue;
        };
        for runtime in runtimes
            .iter()
            .filter(|runtime| runtime.provider == provider)
        {
            if runtime.token_hash.trim().is_empty() {
                return Err("registered runtime token identity unavailable".into());
            }
            let key =
                adk_session::build_namespaced_session_key(&runtime.token_hash, &provider, name);
            keys.entry(key).or_insert_with(|| KeyReceipts {
                name: name.clone(),
                rows: Vec::new(),
            });
        }
    }
    type Row = (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
        bool,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT id, owned_tmux_session, turn_id, result_json ->> 'channel_id',
                result_json ->> 'discord_thread_id' IS NOT DISTINCT FROM $2,
                status IS NOT DISTINCT FROM 'running'
           FROM routine_runs
          WHERE owned_tmux_session = ANY($1) OR result_json ->> 'discord_thread_id' = $2
          ORDER BY owned_tmux_session, id",
    )
    .bind(keys.keys().cloned().collect::<Vec<_>>())
    .bind(thread.to_string())
    .fetch_all(pool)
    .await
    .map_err(|error| format!("routine ownership read: {error}"))?;
    let mut runs = ThreadRuns::None;
    for (id, key, turn_id, channel_id, in_thread, running) in rows {
        if in_thread {
            runs = match (runs, running) {
                (ThreadRuns::Running, _) | (_, true) => ThreadRuns::Running,
                _ => ThreadRuns::Settled,
            };
        }
        let Some(proof) = key.as_ref().and_then(|key| keys.get_mut(key)) else {
            if in_thread {
                continue;
            }
            return Err("foreign routine receipt key".into());
        };
        proof.rows.push(ReceiptRow {
            id,
            turn_id,
            channel_id,
        });
    }
    Ok(RoutineEvidence { keys, thread: runs })
}

#[cfg(test)]
#[path = "routine_registered_receipt_tests.rs"]
mod registered_receipt_tests;
