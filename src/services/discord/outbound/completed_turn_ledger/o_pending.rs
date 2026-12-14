//! Captured O input context survives row retirement; only whole-episode proof completes it.

use super::super::{
    o_delivery_evidence,
    o_delivery_manifest::{self as manifest, Manifest, Query},
    o_writer_io::GatewayPort,
};
use super::*;
use crate::services::discord::{
    SharedData,
    inflight::InflightTurnState,
    serenity,
    turn_view_reconciler::{self, CompletionView, CompletionViewResult},
};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    through: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    view_owed: Option<CompletionView>,
}

impl Pending {
    fn evictable(&self) -> bool {
        self.origins.is_empty() && self.view_owed.is_none()
    }
}

fn directory(provider: &ProviderKind) -> Option<PathBuf> {
    Some(
        runtime_store::runtime_root()?
            .join("discord_pending_o_deliveries")
            .join(provider.as_str()),
    )
}

fn path(provider: &ProviderKind, channel: u64) -> Option<PathBuf> {
    Some(directory(provider)?.join(format!("{channel}.json")))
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
    pending.retain(|p| !p.evictable() || now.saturating_sub(p.captured_ms) <= LEDGER_RETENTION_MS);
    pending.push(captured);
    let mut bytes = serde_json::to_vec(&pending).ok()?.len();
    while pending.len() > LEDGER_ENTRY_CAP || bytes > PENDING_BYTES {
        let oldest = pending[..pending.len() - 1]
            .iter()
            .position(Pending::evictable)?;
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
    let end = match captured.through {
        Some(end) => end,
        None => std::fs::metadata(path).ok()?.len(),
    };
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

fn can_mark_input_done(row: &InflightTurnState) -> bool {
    row.user_msg_id != 0
        && !row.silent_turn
        && !crate::services::discord::is_synthetic_headless_message_id_raw(row.user_msg_id)
}

/// A real Discord input whose native turn was not interrupted and whose answer O posts.
pub(in crate::services::discord) fn o_answers_input(row: &InflightTurnState) -> bool {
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
) -> bool {
    if row.user_msg_id != message.get() || !o_answers_input(row) {
        return true;
    }
    let retained = capture_before_archive(&shared.provider, row, None)
        .await
        .is_ok();
    if retained {
        schedule_projection(shared, &shared.provider, row.channel_id);
    }
    retained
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
    capture_context(provider, row, None, false).await.is_ok()
}

pub type TerminalSource<'a> = (&'a Path, (u64, u64), (u64, u64), &'a str);

pub async fn capture_before_archive(
    provider: &ProviderKind,
    row: &InflightTurnState,
    closed: Option<TerminalSource<'_>>,
) -> Result<bool, &'static str> {
    capture_context(provider, row, closed, true)
        .await
        .map_err(|()| "completion view was not durably recorded")
}

async fn capture_context(
    provider: &ProviderKind,
    row: &InflightTurnState,
    closed: Option<TerminalSource<'_>>,
    view_only: bool,
) -> Result<bool, ()> {
    if !o_answers_input(row) {
        return if view_only { Ok(false) } else { Err(()) };
    }
    let (provider, row) = (provider.clone(), row.clone());
    let closed = closed
        .map(|(path, file, range, session)| (path.to_owned(), file, range, session.to_owned()));
    let deadline = Instant::now() + std::time::Duration::from_millis(250);
    tokio::task::spawn_blocking(move || {
        let closed = closed
            .as_ref()
            .map(|(path, file, range, session)| (path.as_path(), *file, *range, session.as_str()));
        capture_blocking(&provider, &row, deadline, closed, view_only)
    })
    .await
    .map_err(|error| {
        tracing::warn!(%error, "O input context capture worker failed");
    })?
}

fn completion_view(row: &InflightTurnState) -> Result<Option<CompletionView>, String> {
    let Some(nonce) = row.turn_nonce.as_deref().filter(|nonce| !nonce.is_empty()) else {
        return Ok(None);
    };
    let mut channels = vec![row.channel_id];
    channels.extend(row.logical_channel_id);
    channels.extend(row.input_origin_ids.iter().filter_map(|origin| {
        let origin = origin.strip_prefix("dlg:").unwrap_or(origin);
        let origin = origin.strip_suffix("#delivered").unwrap_or(origin);
        let (channel, message) = origin.strip_prefix("discord:")?.split_once(':')?;
        (message.parse::<u64>().ok()? == row.user_msg_id).then_some(channel.parse::<u64>().ok()?)
    }));
    channels.sort_unstable();
    channels.dedup();
    let mut view = None;
    for channel in channels.into_iter().filter(|&channel| channel != 0) {
        if let Some(candidate) = turn_view_reconciler::capture_completion_view(
            &row.provider,
            channel,
            row.user_msg_id,
            row.born_generation,
            nonce,
        )? {
            if view.is_some() {
                return Err("more than one original completion reaction owner".into());
            }
            view = Some(candidate);
        }
    }
    Ok(view)
}

fn capture_blocking(
    provider: &ProviderKind,
    row: &InflightTurnState,
    deadline: Instant,
    closed: Option<TerminalSource<'_>>,
    view_only: bool,
) -> Result<bool, ()> {
    use crate::db::turns::TerminalOutcome;
    use crate::services::agent_protocol::NativeTerminalKind;
    let path_hint = row
        .output_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(Path::new);
    let pinned_start = row.herdr_turn_start.as_ref().filter(|record| {
        row.turn_nonce.as_deref() == Some(record.turn_nonce.as_str())
            && row.hosted_execution_nonce.as_deref() == Some(record.start.execution_nonce.as_str())
            && path_hint.is_none_or(|path| path == record.start.source.as_path())
    });
    let path_hint = path_hint.or_else(|| pinned_start.map(|record| record.start.source.as_path()));
    let known_file = row
        .tui_terminal_source_file_identity
        .or_else(|| pinned_start.and_then(|record| record.start.file));
    let row_end = row
        .turn_start_offset
        .zip(known_file)
        .zip(path_hint)
        .zip(row.session_id.as_deref())
        .filter(|(((start, _), _), session)| {
            row.last_offset > *start
                && !session.is_empty()
                && row.tui_terminal_kind == Some(NativeTerminalKind::Completed)
        })
        .map(|(((start, file), path), session)| (path, file, (start, row.last_offset), session));
    let exact = match closed {
        Some((path, file, (start, through), session))
            if start < through
                && !session.is_empty()
                && path_hint.is_none_or(|named| named == path)
                && known_file.is_none_or(|known| known == file)
                && row
                    .session_id
                    .as_deref()
                    .is_none_or(|named| named == session) =>
        {
            Some((path, file, (start, through), session))
        }
        Some(_) => None,
        None => row_end,
    };
    let view_owed = if row
        .terminal_receipt
        .is_none_or(|receipt| receipt.outcome == TerminalOutcome::Completed)
    {
        completion_view(row).map_err(|error| {
            tracing::warn!(channel_id = row.channel_id, %error, "O completion reaction owner not confirmed");
        })?
    } else {
        None
    };
    if view_only && view_owed.is_some() && exact.is_none() {
        tracing::warn!(
            channel_id = row.channel_id,
            "O completion reaction has no exact terminal source"
        );
        return Err(());
    }
    let view_owed = view_owed.filter(|_| exact.is_some());
    let owes_view = view_owed.is_some();
    if view_only && !owes_view {
        return Ok(false);
    }
    let source = exact.map(|(path, _, _, _)| path).or(path_hint);
    let exact_file = exact.map(|(_, file, _, _)| file).or(known_file);
    let start = exact
        .map(|(_, _, (start, _), _)| start)
        .or(row.turn_start_offset)
        .or_else(|| pinned_start.map(|record| record.start.offset));
    let Some(nonce) = row.turn_nonce.as_ref().filter(|n| !n.is_empty()) else {
        return Err(());
    };
    let Some(path) = path(provider, row.channel_id) else {
        return Err(());
    };
    let file = exact_file.or_else(|| {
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
        session: exact
            .map(|(_, _, _, session)| session.to_owned())
            .or_else(|| row.session_id.clone()),
        path: source.map(Path::to_owned),
        file,
        start,
        input: row.user_text.clone(),
        body: row.full_response.clone(),
        captured_ms: now_epoch_ms(),
        manifest: None,
        through: exact.map(|(_, _, (_, end), _)| end),
        view_owed,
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
            let exact_view = old.view_owed.is_some() || captured.view_owed.is_some();
            let extends =
                |candidate: &str, prefix: &str| exact_view && candidate.starts_with(prefix);
            if old.session != captured.session
                || (old.body != captured.body
                    && !extends(&captured.body, &old.body)
                    && !extends(&old.body, &captured.body))
                || old.path != captured.path
                || old.file != captured.file
                || old.start != captured.start
                || old.input != captured.input
                || (old.through.is_some() == captured.through.is_some()
                    && matches!((&old.manifest, &captured.manifest), (Some(a), Some(b)) if a != b))
                || matches!((old.through, captured.through), (Some(a), Some(b)) if a != b)
                || matches!((&old.view_owed, &captured.view_owed), (Some(a), Some(b)) if a != b)
            {
                return None;
            }
            if old.through.is_none() && captured.through.is_some() {
                old.manifest = captured.manifest;
            } else {
                old.manifest = old.manifest.or(captured.manifest);
            }
            if extends(&captured.body, &old.body) {
                old.body = captured.body;
            }
            old.through = old.through.or(captured.through);
            old.view_owed = old.view_owed.or(captured.view_owed);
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
        return Err(());
    }
    Ok(owes_view)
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
) -> anyhow::Result<bool> {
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
    let turn = discord_turn_id(channel, captured.id);
    record_turn_receipt(
        pool,
        &TurnReceipt {
            turn_id: &turn,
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
    .await?;
    if captured.view_owed.is_none() {
        return Ok(false);
    }
    let receipts: Vec<String> = sqlx::query_scalar(
        "SELECT terminal_outcome FROM turns
          WHERE turn_id=$1 AND provider=$2 AND terminal_confirmed_at IS NOT NULL
         UNION
         SELECT terminal_outcome FROM turns_archive
          WHERE turn_id=$1 AND provider=$2 AND terminal_confirmed_at IS NOT NULL",
    )
    .bind(&turn)
    .bind(provider.as_str())
    .fetch_all(pool)
    .await?;
    match receipts.as_slice() {
        [outcome] => Ok(outcome == TerminalOutcome::Completed.as_str()),
        _ => anyhow::bail!("exact completion reaction receipt is not confirmed"),
    }
}

pub fn schedule_projection(shared: &Arc<SharedData>, provider: &ProviderKind, channel: u64) {
    let (shared, provider) = (shared.clone(), provider.clone());
    crate::services::discord::task_supervisor::spawn_observed(
        "o_completion_projection",
        async move {
            project(&shared, &provider, channel).await;
        },
    );
}

async fn settle_view(shared: &SharedData, path: PathBuf, captured: Pending, deadline: Instant) {
    let Some(view) = captured.view_owed.as_ref() else {
        return;
    };
    let result = tokio::time::timeout_at(
        deadline,
        turn_view_reconciler::settle_completion_view(shared, view),
    )
    .await;
    if !matches!(
        result,
        Ok(CompletionViewResult::Applied
            | CompletionViewResult::AlreadyApplied
            | CompletionViewResult::Gone
            | CompletionViewResult::Superseded)
    ) {
        return;
    }
    let flushed = tokio::task::spawn_blocking(move || -> Option<()> {
        let lock = delivery_record::lock_record_path(&path).ok()?;
        let mut pending = read(&path)?;
        if let Some(position) = pending.iter().position(|p| *p == captured) {
            pending.remove(position);
            save(&path, &pending)?;
        }
        drop(lock);
        Some(())
    })
    .await
    .ok()
    .flatten();
    if flushed.is_none() {
        tracing::warn!("O completion reaction acknowledgement remains pending");
    }
}

pub fn start_owed_view_projection(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> tokio::task::JoinHandle<()> {
    let (shared, provider) = (shared.clone(), provider.clone());
    crate::services::discord::task_supervisor::spawn_observed(
        "o_owed_view_projection",
        async move {
            project_owed_views(&shared, &provider).await;
        },
    )
}

async fn project_owed_views(shared: &SharedData, provider: &ProviderKind) {
    let Some(dir) = directory(provider) else {
        return;
    };
    let mut channels = tokio::task::spawn_blocking(move || {
        runtime_store::collect_pending_channels(&dir, |channel| {
            let file = dir.join(format!("{channel}.json"));
            match read(&file) {
                Some(pending) if pending.iter().any(|entry| entry.view_owed.is_some()) => vec![()],
                _ => Vec::new(),
            }
        })
        .into_iter()
        .map(|(channel, ())| channel)
        .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    channels.sort_unstable();
    channels.dedup();
    for channel in channels {
        if cutover::intake_route::remote_writer(provider.as_str(), channel).is_none() {
            project_pending(shared, provider, channel, true).await;
        }
    }
}

/// Retain captured inputs while proof or receipt publication is pending, including on quiet sweeps.
pub async fn project(shared: &SharedData, provider: &ProviderKind, channel: u64) {
    project_pending(shared, provider, channel, false).await;
}

async fn project_pending(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    only_views: bool,
) {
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
        if only_views && captured.view_owed.is_none() {
            continue;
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
        let (shared_published, complete_view) = match (shared.pg_pool.as_ref(), proof.as_ref()) {
            (Some(pool), Some(proof)) => {
                let publish =
                    publish_shared_delivery(pool, provider, channel, &captured, proof.posted_ms);
                let result = tokio::time::timeout_at(deadline, publish).await;
                if !matches!(&result, Ok(Ok(_))) {
                    tracing::warn!(
                        channel_id = channel,
                        ?result,
                        "O shared completion retained for retry"
                    );
                }
                match result {
                    Ok(Ok(complete_view)) => (true, complete_view),
                    _ => (false, false),
                }
            }
            (None, Some(_)) => (captured.evictable(), false),
            _ => (true, false),
        };
        let (record, provider) = (path.clone(), provider.clone());
        let has_body = stored
            .or(derived.as_ref())
            .is_some_and(|plan| !plan.body.trim().is_empty());
        let publication = tokio::task::spawn_blocking(move || -> Option<Option<Pending>> {
            let lock = delivery_record::lock_record_path(&record).ok()?;
            let mut pending = read(&record)?;
            let position = pending.iter().position(|p| *p == captured)?;
            if (proof.is_none() || !shared_published || captured.view_owed.is_some())
                && let Some(plan) = derived
            {
                pending[position].manifest = Some(plan);
                save(&record, &pending)?;
            }
            let Some(proof) = proof else {
                return Some(None);
            };
            let ledger_path = ledger_path(&provider, channel)?;
            let outcome = mutate_at(&ledger_path, now_epoch_ms(), |ledger| {
                insert(ledger, &captured, proof.posted_ms)
            });
            if !matches!(outcome, Ok(Publication::Published(ParentSync::Flushed))) {
                return None;
            }
            if !shared_published {
                return Some(None);
            }
            let view = if complete_view && has_body && pending[position].view_owed.is_some() {
                Some(pending.swap_remove(position))
            } else {
                pending.remove(position);
                save(&record, &pending)?;
                None
            };
            drop(lock);
            Some(view)
        })
        .await
        .ok()
        .flatten();
        match publication {
            Some(Some(ready))
                if cutover::intake_route::remote_writer(shared.provider.as_str(), channel)
                    .is_none() =>
            {
                settle_view(shared, path.clone(), ready, deadline).await
            }
            Some(Some(_)) => {}
            Some(None) => {}
            None => tracing::debug!(
                channel_id = channel,
                "O completion projection retained for retry"
            ),
        }
    }
}

#[cfg(test)]
#[path = "o_pending_tests.rs"]
mod tests;
