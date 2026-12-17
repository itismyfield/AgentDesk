use super::*;
use crate::db::session_transcripts::{
    NativeTranscriptRevision, NativeTranscriptWrite, PersistSessionTranscript,
    SessionTranscriptEvent, capture_native_transcript_revision, persist_native_completion_cas_db,
};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::outbound::completed_turn_ledger::o_pending;
use crate::services::discord::turn_finalizer::transcript_lines::{
    WatcherToolState, process_watcher_lines,
};
use crate::services::discord::turn_view_reconciler::{TurnViewOwner, TurnViewTarget};
use crate::services::tui_input::human_frame::history::v2::Source;
use crate::services::tui_input::human_frame::history::v2::native::{Disposition, Settlement};
use crate::services::tui_o::shadow::capture::MAX_PARTIAL_BYTES;
use crate::services::tui_o::writer::input_facts::native::Evidence;
use poise::serenity_prelude::MessageId;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use tracing::Instrument;

#[cfg(any(test, feature = "test-support"))]
#[path = "native_completion_hook_test_support.rs"]
pub mod hook_tests;

/// Records an executed primary's completion once its result is durable and before its row CAS.
/// A missing or replaced row, or an unreadable run, ends the step without records.
pub async fn record(
    shared: &Arc<SharedData>,
    settlement: &Settlement,
    evidence: &Evidence,
    key: TurnKey,
    captured: Option<&InflightTurnState>,
    actor: Option<&CancelToken>,
) {
    let (Some(source), Some(episode), Some(captured)) = (
        evidence.ticket.source.as_ref(),
        evidence.ticket.owning_episode.as_ref(),
        captured,
    ) else {
        return;
    };
    if !matches!(
        evidence.disposition,
        Disposition::Executed | Disposition::Cancelled
    ) {
        return;
    }
    #[cfg(any(test, feature = "test-support"))]
    let _registry_lock = hook_tests::lock_registry();
    let Some(saved) = &settlement.outcome else {
        return;
    };
    if settlement.ticket != evidence.ticket
        || settlement.cleanup_complete
        || saved.disposition != evidence.disposition
    {
        return;
    }
    let row = match crate::services::discord::inflight::load_inflight_state_read_only_result(
        &ProviderKind::Claude,
        key.channel_id.get(),
    ) {
        Ok(Some(row)) => row,
        _ => return,
    };
    // Only the live row of this exact turn; a stale capture never revives a cleared one.
    if !super::super::NativeCleanup::matches_row(&row, key, source)
        || row.started_at != captured.started_at
        || row.turn_start_offset != captured.turn_start_offset
        || row.user_msg_id == 0
    {
        return;
    }
    let owns_intake = row.channel_id == evidence.ticket.channel_id
        && row.user_msg_id == episode.user_message_id
        && row.born_generation == episode.generation
        && row.turn_nonce.as_deref() == Some(episode.turn_nonce.as_str())
        && saved.range == Some([evidence.range.0, evidence.range.1]);
    if evidence.disposition == Disposition::Cancelled {
        if owns_intake
            && !row.silent_turn
            && serde_json::to_value(evidence)
                .is_ok_and(|proof| saved.extra.get("native_proof") == Some(&proof))
            && classifier_aborted(evidence, source)
        {
            let target = TurnViewTarget::intake_user_message(
                key.channel_id,
                MessageId::new(row.user_msg_id),
            );
            let owner =
                TurnViewOwner::for_message(target.channel_id, target.message_id, key.generation);
            shared
                .turn_view_reconciler
                .note_classifier_abort(
                    shared,
                    target,
                    owner,
                    still_owns_classifier_view(shared, key, &row, source, actor),
                )
                .await;
        }
        return;
    }
    match read_run(evidence, source) {
        Ok((body, events)) => {
            if owns_intake {
                o_pending::mark_done(
                    shared,
                    &row,
                    MessageId::new(row.user_msg_id),
                    "native_input_turn_done",
                )
                .await;
            }
            write(shared, &row, &source.session_id, &body, &events, actor).await;
        }
        Err(error) => tracing::warn!(
            channel_id = row.channel_id,
            user_msg_id = row.user_msg_id,
            %error,
            "native completion run unreadable; its records are skipped"
        ),
    }
}

fn classifier_aborted(evidence: &Evidence, source: &Source) -> bool {
    let Some((start, end)) = evidence.closer_range else {
        return false;
    };
    if start < evidence.range.0
        || end != evidence.range.1
        || start >= end
        || end - start > MAX_PARTIAL_BYTES as u64
    {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(&source.transcript) else {
        return false;
    };
    let Ok(before) = super::native_terminal::stamp(source, &file) else {
        return false;
    };
    let length = end - start;
    let mut bytes = Vec::new();
    if before.len < end
        || file.seek(SeekFrom::Start(start)).is_err()
        || (&mut file).take(length).read_to_end(&mut bytes).is_err()
        || bytes.len() as u64 != length
        || !super::native_terminal::stamp(source, &file).is_ok_and(|after| {
            after.dev == before.dev && after.ino == before.ino && after.len >= end
        })
    {
        return false;
    }
    evidence.matches_classifier_closer(&bytes)
}

async fn still_owns_classifier_view(
    shared: &SharedData,
    key: TurnKey,
    row: &InflightTurnState,
    source: &Source,
    actor: Option<&CancelToken>,
) -> bool {
    let slot = match shared.mailbox_peek(key.channel_id) {
        Some(mailbox) => {
            let Ok(snapshot) = mailbox.try_snapshot().await else {
                return false;
            };
            Some(snapshot)
        }
        None => None,
    };
    let current_actor = slot.as_ref().and_then(|slot| slot.cancel_token.as_deref());
    match (actor, current_actor) {
        (Some(expected), Some(current))
            if key.generation == shared.restart.current_generation
                && std::ptr::eq(expected, current)
                && slot.as_ref().is_some_and(|slot| {
                    slot.active_user_message_id.map(MessageId::get) == Some(key.user_msg_id)
                        && key.matches_episode_nonce(slot.active_turn_nonce.as_deref())
                }) => {}
        (None, None) if key.generation < shared.restart.current_generation => {}
        _ => return false,
    }
    crate::services::discord::inflight::load_inflight_state_read_only_result(
        &ProviderKind::Claude,
        key.channel_id.get(),
    )
    .is_ok_and(|current| {
        current.is_some_and(|current| {
            super::super::NativeCleanup::matches_row(&current, key, source)
                && current.started_at == row.started_at
                && current.turn_start_offset == row.turn_start_offset
        })
    })
}

/// [`record`] for a live result before its actor drive.
pub(in crate::services::discord::turn_finalizer) async fn record_live(
    shared: &Arc<SharedData>,
    settlement: &Settlement,
    work: &super::super::NativeCleanup,
) {
    if let Some((key, actor)) = &work.admission.cleanup {
        record(
            shared,
            settlement,
            &work.admission.evidence,
            *key,
            work.row.as_ref(),
            Some(actor),
        )
        .await;
    }
}

pub(in crate::services::discord::turn_finalizer) fn capture_stamp(
    source: &Source,
    file: &std::fs::File,
) -> Result<crate::services::tui_o::shadow::capture::Fingerprint, String> {
    super::native_terminal::stamp(source, file)
}

/// The body and events of the run alone: from its opener (never an earlier enqueue) to its closer.
fn read_run(
    evidence: &Evidence,
    source: &Source,
) -> Result<(String, Vec<SessionTranscriptEvent>), String> {
    let (start, end) = evidence.range;
    let start = evidence
        .run
        .as_ref()
        .map_or(start, |run| run.start.max(start));
    let file = std::fs::File::open(&source.transcript).map_err(|e| e.to_string())?;
    if super::native_terminal::stamp(source, &file)?.len < end || start > end {
        return Err("native completion range is not in the source".into());
    }
    let mut file = BufReader::new(file);
    let mut tools = match &evidence.run {
        Some(run) => {
            // The membership can follow the opener. Use its timestamp without widening replay.
            WatcherToolState::for_native_claude_run(
                read_opener_timestamp(&mut file, run.start, end),
                &source.session_id,
            )
        }
        None => WatcherToolState::new(),
    };
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(start))
        .map_err(|e| e.to_string())?;
    file.take(end - start)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 != end - start {
        return Err("native completion range read short".into());
    }
    let mut buffer = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    // A raw closer is the file's unterminated last record.
    if !buffer.ends_with('\n') {
        buffer.push('\n');
    }
    let mut state = crate::services::session_backend::StreamLineState::new();
    let mut body = String::new();
    while !buffer.is_empty() {
        let before = buffer.len();
        process_watcher_lines(&mut buffer, &mut state, &mut body, &mut tools);
        // A follower's prompt joined this same run; the run's answer continues past it.
        if buffer.len() == before {
            match buffer.find('\n') {
                Some(end) => drop(buffer.drain(..=end)),
                None => break,
            }
        }
    }
    tools.attach_native_claude_tools(&source.transcript);
    Ok((body, tools.transcript_events))
}

fn read_opener_timestamp(
    file: &mut BufReader<std::fs::File>,
    start: u64,
    end: u64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut line = Vec::new();
    file.take(end - start).read_until(b'\n', &mut line).ok()?;
    claude_transcript_line_timestamp(&serde_json::from_slice(&line).ok()?)
}

/// The run's own session becomes the channel's stored and cached provider selector, as a bridge
/// turn end leaves it; a channel cleared since the turn began stays empty.
async fn record_selector(shared: &Arc<SharedData>, row: &InflightTurnState, session: &str) {
    // A pane that already left this session keeps the one it runs now.
    let rotated = row
        .tmux_session_name
        .as_deref()
        .and_then(crate::services::tui_prompt_dedupe::claude_session_rotation_for_tmux)
        .filter(|rotation| rotation.left_session_ids.iter().any(|left| left == session))
        .map(|rotation| rotation.new_session_id);
    let session = rotated.as_deref().unwrap_or(session);
    let channel = ChannelId::new(row.channel_id);
    let live = shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .map(|live| live.cleared);
    if live == Some(true) {
        return;
    }
    if let (Some(pool), Some(key)) = (shared.pg_pool.as_ref(), row.session_key.as_deref()) {
        let started = *MessageId::new(row.user_msg_id).created_at();
        let store = crate::db::dispatched_sessions::rotation_selector::store_provider_selector_pg;
        match store(pool, key, session, &row.channel_id.to_string(), started)
            .instrument(crate::logging::pg_census::path(
                "native_completion.selector",
            ))
            .await
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::warn!(channel_id = row.channel_id, %error, "native selector not stored")
            }
        }
    }
    let mut data = shared.core.lock().await;
    if let Some(live) = data.sessions.get_mut(&channel).filter(|live| !live.cleared) {
        live.restore_provider_session(Some(session.to_string()));
    }
}

async fn persist_transcript(
    pool: Option<&sqlx::PgPool>,
    row: &InflightTurnState,
    body: &str,
    events: &[SessionTranscriptEvent],
    turn_id: &str,
    channel_context: bool,
    expected: Option<&NativeTranscriptRevision>,
) -> anyhow::Result<NativeTranscriptWrite> {
    let channel = ChannelId::new(row.channel_id);
    let channel_text = row.channel_id.to_string();
    let observed;
    let expected = match expected {
        Some(expected) => expected,
        None => {
            let pool = pool.ok_or_else(|| {
                anyhow::anyhow!("postgres pool is required to persist transcript")
            })?;
            let captured = capture_native_transcript_revision(pool, turn_id, &channel_text)
                .instrument(crate::logging::pg_census::path(
                    "native_completion.transcript_revision",
                ))
                .await?;
            observed = if owns_transcript_projection(row)? {
                captured
            } else {
                captured.insert_only()
            };
            &observed
        }
    };
    let binding = crate::services::discord::settings::resolve_role_binding(
        channel,
        row.channel_name.as_deref(),
    );
    persist_native_completion_cas_db(
        pool,
        PersistSessionTranscript {
            turn_id,
            session_key: row.session_key.as_deref(),
            channel_id: Some(channel_text.as_str()),
            agent_id: binding.as_ref().map(|binding| binding.role_id.as_str()),
            provider: Some(ProviderKind::Claude.as_str()),
            dispatch_id: row.dispatch_id.as_deref(),
            user_message: &row.user_text,
            assistant_message: body,
            events,
            duration_ms: crate::services::discord::recovery_engine::analytics_transcript::recovered_turn_duration_ms(Some(
                row.started_at.as_str(),
            )),
            turn_started_at_millis:
                crate::db::session_transcripts::discord_message_started_at_millis(Some(
                    MessageId::new(row.user_msg_id),
                )),
        },
        channel_context,
        expected,
    )
    .instrument(crate::logging::pg_census::path(
        "native_completion.transcript",
    ))
    .await
}

fn owns_transcript_projection(row: &InflightTurnState) -> anyhow::Result<bool> {
    use crate::services::discord::inflight::InflightTurnIdentity;
    let latest = crate::services::discord::inflight::load_inflight_state_read_only_result(
        &ProviderKind::Claude,
        row.channel_id,
    )
    .map_err(anyhow::Error::msg)?;
    Ok(latest.is_some_and(|current| {
        InflightTurnIdentity::from_state(row).matches_state(&current)
            && current.provider == row.provider
            && current.channel_id == row.channel_id
            && current.born_generation == row.born_generation
            && current.turn_nonce == row.turn_nonce
            && current.hosted_execution_nonce == row.hosted_execution_nonce
            && current.session_id == row.session_id
            && current.output_path == row.output_path
    }))
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(in crate::services::discord::turn_finalizer) struct CompletionPayload {
    body: String,
    events: Vec<SessionTranscriptEvent>,
}

impl CompletionPayload {
    pub(in crate::services::discord::turn_finalizer) fn capture(
        evidence: &Evidence,
    ) -> Result<Self, String> {
        use crate::services::tui_o::shadow::capture::MAX_PARTIAL_BYTES;
        let source = evidence
            .ticket
            .source
            .as_ref()
            .ok_or("missing native completion source")?;
        if evidence.range.1.saturating_sub(evidence.range.0) > MAX_PARTIAL_BYTES as u64 {
            return Err("native completion exceeds capture budget".into());
        }
        let file = std::fs::File::open(&source.transcript).map_err(|error| error.to_string())?;
        let stamp = capture_stamp(source, &file)?;
        let (body, events) = read_run(evidence, source)?;
        if capture_stamp(source, &file)? != stamp {
            return Err("native completion source changed during capture".into());
        }
        Ok(Self { body, events })
    }

    pub(in crate::services::discord::turn_finalizer) async fn persist(
        &self,
        shared: &Arc<SharedData>,
        row: &InflightTurnState,
        expected: Option<&NativeTranscriptRevision>,
    ) -> Result<bool, String> {
        if self.body.trim().is_empty() && expected.is_none() {
            return Ok(true);
        }
        let channel = ChannelId::new(row.channel_id);
        let turn_id = crate::db::turns::discord_turn_id(row.channel_id, row.user_msg_id);
        let (isolated, routine) = crate::services::discord::turn_bridge::native_completion_scope(
            shared, channel, &turn_id, row,
        )
        .await;
        if !self.body.trim().is_empty() && (routine || !isolated) {
            let written = persist_transcript(
                shared.pg_pool.as_ref(),
                row,
                &self.body,
                &self.events,
                &turn_id,
                !row.routine_presentation.isolated_run(),
                expected,
            )
            .await
            .map_err(|error| error.to_string())?;
            if written != NativeTranscriptWrite::Committed {
                return Err("native completion transcript revision changed".into());
            }
        }
        Ok(isolated)
    }

    pub(in crate::services::discord::turn_finalizer) async fn restore_metadata(
        shared: &Arc<SharedData>,
        row: &InflightTurnState,
        session: &str,
        isolated: bool,
        clear_protected: bool,
    ) -> Result<(), String> {
        if !owns_transcript_projection(row).map_err(|error| error.to_string())? {
            return Ok(());
        }
        o_pending::mark_done(
            shared,
            row,
            MessageId::new(row.user_msg_id),
            "native_input_turn_done",
        )
        .await;
        if row.replay_receipt_id.is_some() || row.replay_rerun_blocked() {
            return Ok(());
        }
        let owns_channel = !isolated && !row.routine_presentation.isolated_run();
        if owns_channel && !clear_protected {
            record_selector(shared, row, session).await;
        }
        Ok(())
    }
}

async fn write(
    shared: &Arc<SharedData>,
    row: &InflightTurnState,
    session: &str,
    body: &str,
    events: &[SessionTranscriptEvent],
    actor: Option<&CancelToken>,
) {
    let pool = shared.pg_pool.as_ref();
    let channel = ChannelId::new(row.channel_id);
    let turn_id = format!("discord:{}:{}", row.channel_id, row.user_msg_id);
    let answered = !body.trim().is_empty();
    let (isolated, routine) = crate::services::discord::turn_bridge::native_completion_scope(
        shared, channel, &turn_id, row,
    )
    .instrument(crate::logging::pg_census::path("native_completion.scope"))
    .await;
    let isolated_run = row.routine_presentation.isolated_run();
    if answered && (routine || !isolated) {
        match persist_transcript(pool, row, body, events, &turn_id, !isolated_run, None).await {
            Ok(NativeTranscriptWrite::Committed) => {}
            Ok(NativeTranscriptWrite::Changed) => {
                tracing::warn!(%turn_id, "native completion transcript revision changed");
                return;
            }
            Err(error) => {
                tracing::warn!(%turn_id, %error, "native completion transcript not persisted");
            }
        }
    }
    let owns_channel = !isolated && !isolated_run;
    let unprotected = row.replay_receipt_id.is_none() && !row.replay_rerun_blocked();
    if owns_channel && unprotected && actor.and_then(|actor| actor.replay_attempt()).is_none() {
        record_selector(shared, row, session).await;
    }
}
