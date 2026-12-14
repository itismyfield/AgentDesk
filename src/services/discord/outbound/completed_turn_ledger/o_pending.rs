//! Captured O input context survives row retirement; only whole-episode proof completes it.

use super::super::{
    o_delivery_evidence,
    o_delivery_manifest::{self as manifest, Manifest, Query},
    o_writer_io::GatewayPort,
};
use super::*;
use crate::services::discord::{SharedData, inflight::InflightTurnState, serenity};
use crate::services::tui_o::{cutover, shadow::IDENTITY_VERSION, store::delivery_evidence};
use std::sync::Arc;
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

fn publish(path: &Path, mut pending: Vec<Pending>, captured: Pending) -> Option<()> {
    let now = now_epoch_ms();
    pending.retain(|p| {
        !p.origins.is_empty() || now.saturating_sub(p.captured_ms) <= LEDGER_RETENTION_MS
    });
    pending.push(captured);
    let mut bytes = serde_json::to_vec(&pending).ok()?.len();
    while pending.len() > LEDGER_ENTRY_CAP || bytes > PENDING_BYTES {
        let oldest = pending[..pending.len() - 1]
            .iter()
            .position(|entry| entry.origins.is_empty())?;
        bytes -= serde_json::to_vec(&pending.remove(oldest)).ok()?.len() + 1;
    }
    save(path, &pending)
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

pub(in crate::services::discord) struct ClearProjection {
    pub binding: crate::services::tui_o::shadow::SourceBinding,
    pub projection: crate::services::tui_o::writer::input_facts::native::Projection,
    pub through: u64,
}

pub(in crate::services::discord) fn clear_projection(
    ticket: &crate::services::tui_input::human_frame::history::v2::native::Ticket,
    through: u64,
) -> Result<Option<ClearProjection>, String> {
    use crate::services::tui_o::shadow::{
        CaptureOutcome, CaptureSource, ShadowProvider, SourceBinding, SourceId, capture::SourceCapture,
    };
    use crate::services::tui_o::writer::input_facts::native::Projection;

    let source = ticket.source.as_ref().ok_or("native clear source missing")?;
    source.validate(&ticket.key)?;
    if through > manifest::PREFIX_CAP as u64 || through < source.offset {
        return Ok(None);
    }
    let binding = SourceBinding {
        channel_id: ticket.channel_id,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: source.session_id.clone(),
            path: source.transcript.clone(),
            dev: source.file[0],
            ino: source.file[1],
        },
    };
    let err = |error: std::io::Error| error.to_string();
    let cursor = crate::config::runtime_root().and_then(|root| {
        delivery_evidence::source_cursor(
            &root,
            ticket.channel_id,
            &source.transcript,
            (source.file[0], source.file[1]),
        )
    });
    let mut capture = if let Some(cursor) = cursor
        .filter(|cursor| cursor.source == binding.source && cursor.captured_through <= through)
    {
        SourceCapture::reopen(cursor.source, cursor.captured_through, &cursor.prefix_hash).map_err(err)?
    } else {
        SourceCapture::open(binding.source.clone(), 0).map_err(err)?
    };
    while capture.read_through() < through {
        let before = capture.read_through();
        let count = (through - before).min(1024 * 1024);
        if !matches!(capture.poll(count), CaptureOutcome::Batch(_)) || capture.read_through() == before {
            return Ok(None);
        }
    }
    let through = capture.captured_through();
    let (_, projection) =
        Projection::reopen(binding.clone(), through, &capture.prefix_hash()).map_err(err)?;
    Ok(Some(ClearProjection { binding, projection: projection?, through }))
}

pub(in crate::services::discord) fn no_clear_completion(
    channel: u64,
    source: &crate::services::tui_input::human_frame::history::v2::Source,
    start: u64,
    through: u64,
) -> Result<bool, String> {
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
    use crate::services::tui_o::shadow::{
        ShadowProvider, UnitKind,
        capture::{MAX_PARTIAL_BYTES, file_identity},
        identity::{RecordFact, UnitContent, classify},
    };
    let err = |error: std::io::Error| error.to_string();
    if start > through {
        return Ok(false);
    }
    let mut file = fs::File::open(&source.transcript).map_err(err)?;
    let meta = file.metadata().map_err(err)?;
    if file_identity(&meta) != (source.file[0], source.file[1]) || meta.len() < through {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(start.saturating_sub(1))).map_err(err)?;
    if start > 0 {
        let mut boundary = [0];
        file.read_exact(&mut boundary).map_err(err)?;
        if boundary != [b'\n'] {
            return Ok(false);
        }
    }
    let mut reader = BufReader::new(file.take(through - start));
    let mut position = start;
    let mut line = Vec::new();
    let mut has_body = false;
    while position < through {
        line.clear();
        let read = reader.by_ref().take(MAX_PARTIAL_BYTES as u64 + 1).read_until(b'\n', &mut line).map_err(err)?;
        if read > MAX_PARTIAL_BYTES || line.last() != Some(&b'\n') {
            return Ok(false);
        }
        position += read as u64;
        let value: serde_json::Value = serde_json::from_slice(&line).map_err(|error| error.to_string())?;
        if crate::services::tui_turn_state::envelope_is_turn_end_terminator(&ProviderKind::Claude, &value) {
            return Ok(false);
        }
        has_body |= classify(ShadowProvider::Claude, &value)
            .iter().any(|fact| matches!(fact, RecordFact::Unit(_, UnitKind::Body, UnitContent::Payload(_) | UnitContent::Progress(_) | UnitContent::Thinking(_))));
    }
    let current = fs::metadata(&source.transcript).map_err(err)?;
    if file_identity(&current) != (source.file[0], source.file[1]) {
        return Ok(false);
    }
    if !has_body {
        return Ok(true);
    }
    let Some(root) = crate::config::runtime_root() else {
        return Ok(false);
    };
    let deadline = Instant::now() + std::time::Duration::from_millis(250);
    let query = Query {
        provider: &ProviderKind::Claude, channel, path: &source.transcript,
        file: (source.file[0], source.file[1]), range: (start, through),
    };
    let Some(plan) = manifest::build_terminal(&root, query, deadline) else {
        return Ok(false);
    };
    let keys: Vec<_> = plan.pieces.iter().map(|piece| (piece.key.clone(), piece.index)).collect();
    let Some(local) = delivery_evidence::local(&root, channel, &keys, deadline) else {
        return Ok(false);
    };
    Ok(keys.iter().all(|(key, index)| {
        local.latest_piece(key, *index).is_some_and(|(_, record)| {
            matches!(record.outcome, Some(ledger::PieceOutcome::NotSent | ledger::PieceOutcome::Rejected(_)))
        })
    }))
}

fn can_mark_input_done(row: &InflightTurnState) -> bool {
    row.user_msg_id != 0
        && !row.silent_turn
        && !crate::services::discord::is_synthetic_headless_message_id_raw(row.user_msg_id)
}

/// A real Discord input whose native turn was not interrupted and whose answer O posts.
fn o_answers_input(row: &InflightTurnState) -> bool {
    can_mark_input_done(row)
        && row.tui_terminal_kind
            != Some(crate::services::agent_protocol::NativeTerminalKind::Aborted)
        && cutover::peek_o_owns_tui_output_for_channel_quiet(row.channel_id, row.runtime_kind)
            == Ok(true)
}

/// The bridge marks the input here when it deferred the answer to O.
pub(in crate::services::discord) async fn mark_o_done(
    shared: &Arc<SharedData>,
    row: &InflightTurnState,
    message: serenity::MessageId,
) {
    if o_answers_input(row) {
        mark_done(shared, row, message, "bridge_o_turn_done").await;
    }
}

/// Mark the input of a proven turn. Native restore already holds durable execution evidence.
pub(in crate::services::discord) async fn mark_done(
    shared: &Arc<SharedData>,
    row: &InflightTurnState,
    message: serenity::MessageId,
    source: &'static str,
) {
    if !can_mark_input_done(row) {
        return;
    }
    let done =
        crate::services::discord::turn_view_reconciler::note_intake_turn_completed_via_shared;
    let channel = serenity::ChannelId::new(row.channel_id);
    done(shared, channel, message, row.born_generation, source).await;
}

pub async fn capture(provider: &ProviderKind, row: &InflightTurnState) -> bool {
    if !o_answers_input(row) {
        return false;
    }
    let (provider, row) = (provider.clone(), row.clone());
    let deadline = Instant::now() + std::time::Duration::from_millis(250);
    tokio::task::spawn_blocking(move || capture_blocking(&provider, &row, deadline))
        .await
        .unwrap_or(false)
}

fn capture_blocking(provider: &ProviderKind, row: &InflightTurnState, deadline: Instant) -> bool {
    let Some(nonce) = row.turn_nonce.as_ref().filter(|n| !n.is_empty()) else {
        return false;
    };
    let Some(path) = path(provider, row.channel_id) else {
        return false;
    };
    let file = row.tui_terminal_source_file_identity.or_else(|| {
        let file = std::fs::File::open(row.output_path.as_ref()?).ok()?;
        Some(crate::services::tui_o::shadow::capture::file_identity(
            &file.metadata().ok()?,
        ))
    });
    let mut captured = Pending {
        version: 1,
        id: row.user_msg_id,
        source_ids: row.source_message_ids.clone(),
        origins: row.input_origin_ids.clone(),
        nonce: nonce.clone(),
        session: row.session_id.clone(),
        path: row.output_path.as_ref().map(PathBuf::from),
        file,
        start: row.turn_start_offset,
        input: row.user_text.clone(),
        body: row.full_response.clone(),
        captured_ms: now_epoch_ms(),
        manifest: None,
    };
    captured.manifest = build(provider, row.channel_id, &captured, deadline);
    let publish = || -> Option<()> {
        fs::create_dir_all(path.parent()?).ok()?;
        let _lock = delivery_record::lock_record_path(&path).ok()?;
        let mut pending = load(&path)?;
        if let Some(index) = pending
            .iter()
            .position(|p| p.id == captured.id && p.nonce == captured.nonce)
        {
            let mut old = pending.remove(index);
            if old.session != captured.session
                || old.body != captured.body
                || old.path != captured.path
                || old.file != captured.file
                || old.start != captured.start
                || old.input != captured.input
                || matches!((&old.manifest, &captured.manifest), (Some(a), Some(b)) if a != b)
            {
                return None;
            }
            old.manifest = old.manifest.or(captured.manifest);
            old.source_ids.extend(captured.source_ids);
            old.source_ids.sort_unstable();
            old.source_ids.dedup();
            old.origins.extend(captured.origins);
            old.origins.sort();
            old.origins.dedup();
            captured = old;
        }
        publish(&path, pending, captured)
    };
    if publish().is_none() {
        tracing::warn!(
            channel_id = row.channel_id,
            "O input context capture unconfirmed"
        );
        return false;
    }
    true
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
    let Ok(Ok(bot)) = tokio::time::timeout_at(deadline, http.get_current_user()).await else {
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

#[cfg(test)]
#[path = "o_pending_tests.rs"]
mod tests;

#[cfg(test)]
#[tokio::test]
async fn posted_body_without_a_closer_cannot_authorize_clear_cancellation() {
    use crate::services::discord::outbound::o_delivery_evidence::tests::Fixture;
    use crate::services::tui_input::human_frame::history::v2::Source;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let channel = 1_430_000_000_000_018_694;
    let posted = Fixture::new_with_terminal(
        channel, ProviderKind::Claude, &["partial body before clear"], 0,
        Some(serde_json::json!({"type":"system","subtype":"metadata"})),
    ).await;
    assert_eq!(posted.port.messages.lock().unwrap().len(), 1);
    let source = Source {
        provider: "claude".into(),
        target: serde_json::Value::Null,
        session_id: posted.source.session_id.clone(),
        transcript: posted.source.path.clone(),
        file: [posted.source.dev, posted.source.ino],
        offset: 0,
        binding_watermark: None,
    };
    assert!(!no_clear_completion(channel, &source, 0, posted.row.last_offset).unwrap());
    drop(runtime);
}
