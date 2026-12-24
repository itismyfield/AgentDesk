//! Captured O input context survives row retirement; only whole-episode proof completes it.

use super::super::{
    o_delivery_evidence,
    o_delivery_manifest::{self as manifest, Manifest, Query},
    o_writer_io::GatewayPort,
};
use super::*;
use crate::services::discord::SharedData;
use crate::services::tui_o::{shadow::IDENTITY_VERSION, store::delivery_evidence};
use tokio::time::Instant;

const PENDING_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pending {
    version: u8,
    id: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    origins: Vec<String>,
    nonce: String,
    session: Option<String>,
    path: Option<PathBuf>,
    file: Option<(u64, u64)>,
    start: Option<u64>,
    input: String,
    body: String,
    captured_ms: u64,
    manifest: Option<Manifest>,
}

fn path(provider: &ProviderKind, channel: u64) -> Option<PathBuf> {
    Some(
        runtime_store::runtime_root()?
            .join("discord_pending_o_deliveries")
            .join(provider.as_str())
            .join(format!("{channel}.json")),
    )
}

#[cfg(unix)]
pub(in crate::services::discord) fn no_pending(provider: &ProviderKind, channel: u64) -> bool {
    let Some(path) = path(provider, channel) else {
        return false;
    };
    match fs::symlink_metadata(&path) {
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        Ok(meta) => {
            meta.is_file()
                && delivery_evidence::json::<Vec<Pending>>(&path, PENDING_BYTES as u64)
                    .is_some_and(|records| records.is_empty())
        }
    }
}

fn read(path: &Path) -> Option<Vec<Pending>> {
    if !path.exists() {
        return Some(Vec::new());
    }
    let pending: Vec<Pending> = delivery_evidence::json(path, PENDING_BYTES as u64)?;
    pending.iter().all(|p| p.version == 1).then_some(pending)
}

fn load(path: &Path) -> Option<Vec<Pending>> {
    read(path).or_else(|| {
        let quarantine = path.with_extension(format!(
            "json.corrupt-{}-{}",
            now_epoch_ms(),
            uuid::Uuid::new_v4()
        ));
        fs::rename(path, quarantine).ok()?;
        runtime_store::fsync_parent_and_ancestors(path).ok()?;
        Some(Vec::new())
    })
}

fn save(path: &Path, pending: &[Pending]) -> Option<()> {
    let data = serde_json::to_string(pending).ok()?;
    if data.len() > PENDING_BYTES {
        return None;
    }
    runtime_store::atomic_write(path, &data).ok()?;
    runtime_store::fsync_parent_and_ancestors(path).ok()?;
    Some(())
}

fn build(
    provider: &ProviderKind,
    channel: u64,
    captured: &Pending,
    deadline: Instant,
) -> Option<Manifest> {
    let root = crate::config::runtime_root()?;
    let path = captured.path.as_ref()?;
    let end = std::fs::metadata(path).ok()?.len();
    let query = Query {
        provider,
        channel,
        path,
        file: captured.file?,
        range: (captured.start?, end),
    };
    let plan = if captured.manifest.is_some() {
        manifest::build_from_spool(&root, query, deadline)
    } else {
        manifest::build(&root, query, deadline)
    }?;
    if !plan.completed
        || plan.source.session_id != *captured.session.as_ref()?
        || plan.input.as_deref() != Some(captured.input.as_str())
        || (!captured.body.is_empty() && !plan.body.starts_with(&captured.body))
    {
        return None;
    }
    Some(plan)
}

async fn build_from_source(
    provider: &ProviderKind,
    channel: u64,
    captured: &Pending,
    deadline: Instant,
) -> Option<Manifest> {
    let (provider, captured) = (provider.clone(), captured.clone());
    tokio::task::spawn_blocking(move || build(&provider, channel, &captured, deadline))
        .await
        .ok()
        .flatten()
}

fn insert(ledger: &mut CompletedTurnLedger, pending: &Pending, posted_ms: u64) {
    if let Some(entry) = ledger.entries.iter_mut().find(|e| {
        e.user_msg_id == pending.id && e.turn_nonce.as_deref() == Some(pending.nonce.as_str())
    }) {
        entry.committed_at_epoch_ms = entry.committed_at_epoch_ms.max(posted_ms);
    } else {
        let position = ledger
            .entries
            .iter()
            .position(|entry| entry.committed_at_epoch_ms > posted_ms)
            .unwrap_or(ledger.entries.len());
        ledger.entries.insert(
            position,
            CompletedTurnEntry {
                user_msg_id: pending.id,
                turn_nonce: Some(pending.nonce.clone()),
                committed_at_epoch_ms: posted_ms,
            },
        );
    }
}

async fn publish_shared_delivery(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    channel: u64,
    captured: &Pending,
    posted_ms: u64,
) -> anyhow::Result<()> {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, discord_turn_id, record_turn_receipt};
    let mut sources = read_ledger(provider, channel).map_or_else(Vec::new, |ledger| {
        ledger.absorbed_by_episode(captured.id, &captured.nonce)
    });
    sources.extend(&captured.source_ids);
    sources.sort_unstable();
    sources.dedup();
    let mut origins = captured.origins.clone();
    origins.extend(crate::services::discord::receipt_settle::delivery_origins(
        channel,
        captured.id,
        &sources,
    ));
    let confirmed_at = i64::try_from(posted_ms)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .unwrap_or_else(chrono::Utc::now);
    record_turn_receipt(
        pool,
        &TurnReceipt {
            turn_id: &discord_turn_id(channel, captured.id),
            channel_id: &channel.to_string(),
            agent_id: None,
            provider: provider.as_str(),
            session_key: None,
            started_at: None,
            consumed_origin_ids: &origins,
            outcome: TerminalOutcome::Completed,
            confirmed_at,
        },
    )
    .await
}

/// Retain captured inputs while proof or receipt publication is pending, including on quiet sweeps.
pub async fn project(shared: &SharedData, provider: &ProviderKind, channel: u64) {
    let Some(path) = path(provider, channel) else {
        return;
    };
    let snapshot_path = path.clone();
    let snapshot = tokio::task::spawn_blocking(move || {
        if !snapshot_path.exists() {
            return Some(Vec::new());
        }
        let _lock = delivery_record::lock_record_path(&snapshot_path).ok()?;
        load(&snapshot_path)
    })
    .await
    .ok()
    .flatten();
    let Some(snapshot) = snapshot.filter(|p| !p.is_empty()) else {
        return;
    };
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return;
    };
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    let Ok(Ok(bot)) = tokio::time::timeout_at(
        deadline,
        adk_runtime::services::discord_http::admitted(http.get_current_user()),
    )
    .await
    else {
        return;
    };
    let port = GatewayPort::new(http, bot.id.get());
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    for captured in snapshot {
        if Instant::now() >= deadline {
            break;
        }
        let stored = captured.manifest.as_ref();
        let mut proof = None;
        if let Some(plan) = stored {
            proof =
                o_delivery_evidence::episode(&root, shared.pg_pool.as_ref(), &port, plan, deadline)
                    .await;
        }
        let derived =
            if proof.is_none() && stored.is_none_or(|plan| plan.version < IDENTITY_VERSION) {
                build_from_source(provider, channel, &captured, deadline)
                    .await
                    .filter(|current| {
                        stored.is_none_or(|old| {
                            current.source == old.source
                                && current.range == old.range
                                && current.input == old.input
                                && current.body == old.body
                        })
                    })
            } else {
                None
            };
        if let Some(plan) = derived.as_ref() {
            proof =
                o_delivery_evidence::episode(&root, shared.pg_pool.as_ref(), &port, plan, deadline)
                    .await;
        }
        if proof.is_none() && (stored.is_some() || derived.is_none()) {
            continue;
        }
        let shared_published = match (shared.pg_pool.as_ref(), proof.as_ref()) {
            (Some(pool), Some(proof)) => {
                if !crate::services::discord::receipt_settle::legacy_receipt_allowed(
                    provider,
                    &shared.token_hash,
                    channel,
                    captured.id,
                )
                .await
                {
                    continue;
                }
                let publish =
                    publish_shared_delivery(pool, provider, channel, &captured, proof.posted_ms);
                let result = tokio::time::timeout_at(deadline, publish).await;
                if !matches!(&result, Ok(Ok(()))) {
                    tracing::warn!(
                        channel_id = channel,
                        ?result,
                        "O shared completion retained for retry"
                    );
                }
                matches!(result, Ok(Ok(())))
            }
            (None, Some(_)) => captured.origins.is_empty(),
            _ => true,
        };
        let (path, provider) = (path.clone(), provider.clone());
        let publication = tokio::task::spawn_blocking(move || -> Option<()> {
            let _lock = delivery_record::lock_record_path(&path).ok()?;
            let mut pending = read(&path)?;
            let position = pending.iter().position(|p| *p == captured)?;
            let retained = if (proof.is_none() || !shared_published)
                && let Some(plan) = derived
            {
                pending[position].manifest = Some(plan);
                save(&path, &pending)
            } else {
                Some(())
            };
            let Some(proof) = proof else {
                return retained;
            };
            let ledger_path = ledger_path(&provider, channel)?;
            let outcome = mutate_at(&ledger_path, now_epoch_ms(), |ledger| {
                insert(ledger, &captured, proof.posted_ms)
            });
            if !matches!(outcome, Ok(Publication::Published(ParentSync::Flushed))) {
                return None;
            }
            if shared_published {
                pending.remove(position);
                save(&path, &pending)?;
            }
            retained
        })
        .await
        .ok()
        .flatten();
        if publication.is_none() {
            tracing::debug!(
                channel_id = channel,
                "O completion projection retained for retry"
            );
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn store_for_tests(
    provider: &ProviderKind,
    turn: &o_delivery_evidence::tests::RecordedTurn,
) -> Option<()> {
    let mut captured = Pending {
        version: 1,
        id: turn.user_msg_id,
        source_ids: turn.source_message_ids.clone(),
        origins: Vec::new(),
        nonce: turn.turn_nonce.clone()?,
        session: Some("native-session".into()),
        path: Some(turn.output_path.clone()),
        file: Some(turn.file),
        start: Some(turn.turn_start_offset),
        input: "input".into(),
        body: turn.body.clone(),
        captured_ms: now_epoch_ms(),
        manifest: None,
    };
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    captured.manifest = build_from_source(provider, turn.channel_id, &captured, deadline).await;
    let path = path(provider, turn.channel_id)?;
    fs::create_dir_all(path.parent()?).ok()?;
    save(&path, &[captured])
}

#[cfg(test)]
#[path = "o_pending_tests.rs"]
mod tests;
