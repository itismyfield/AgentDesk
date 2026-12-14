use super::*;
use crate::db::session_transcripts::{PersistSessionTranscript, SessionTranscriptEvent};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::outbound::completed_turn_ledger::o_pending;
use crate::services::discord::turn_finalizer::transcript_lines::{
    WatcherToolState, process_watcher_lines,
};
use crate::services::tui_input::human_frame::history::v2::Source;
use crate::services::tui_input::human_frame::history::v2::native::{Disposition, Settlement};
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
    if evidence.disposition != Disposition::Executed {
        return;
    }
    #[cfg(any(test, feature = "test-support"))]
    let _registry_lock = hook_tests::lock_registry();
    let Some(saved) = &settlement.outcome else {
        return;
    };
    if settlement.ticket != evidence.ticket
        || settlement.cleanup_complete
        || saved.disposition != Disposition::Executed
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
    match read_run(evidence, source) {
        Ok((body, events)) => {
            if row.channel_id == evidence.ticket.channel_id
                && row.user_msg_id == episode.user_message_id
                && row.born_generation == episode.generation
                && row.turn_nonce.as_deref() == Some(episode.turn_nonce.as_str())
                && saved.range == Some([evidence.range.0, evidence.range.1])
            {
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

pub(in crate::services::discord::turn_finalizer) async fn settle_controlled_outcome(
    shared: &Arc<SharedData>,
    record: &crate::services::tui_input::human_frame::history::v2::native::RestoredRecord,
    intent: &crate::services::tui_input::human_frame::history::v2::native::control::Intent,
    key: TurnKey,
    witnessed: Option<&InflightTurnState>,
) -> Result<Option<bool>, String> {
    super::super::super::native_prepare::validate_saved_record(record)?;
    let settlement = &record.settlement;
    let ticket = &settlement.ticket;
    let source = ticket
        .source
        .as_ref()
        .ok_or("native control source missing")?;
    let disposition = &settlement
        .outcome
        .as_ref()
        .ok_or("native control outcome missing")?
        .disposition;
    if (*disposition != Disposition::Executed && intent.clear.is_none())
        || intent.namespace != record.namespace
        || intent.ticket != *ticket
        || intent.row.as_ref().is_some_and(|row| !intent.owns_row(row))
    {
        return Err("native control execution evidence changed".into());
    }
    let captured: Option<InflightTurnState> = intent
        .row
        .clone()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| error.to_string())?;
    let Some(row) = captured.as_ref().or(witnessed) else {
        return if intent.clear.is_none() {
            Ok(Some(false))
        } else {
            Err("native control completion custody missing".into())
        };
    };
    if row.user_msg_id != key.user_msg_id
        || row.channel_id != ticket.channel_id
        || !super::super::NativeCleanup::matches_row(row, key, source)
        || witnessed.is_some_and(|witness| {
            row.started_at != witness.started_at
                || row.turn_start_offset != witness.turn_start_offset
        })
    {
        return Err("native control completion row changed".into());
    }
    let current = crate::services::discord::inflight::load_inflight_state_read_only_result(
        &ProviderKind::Claude,
        row.channel_id,
    )?;
    if current.as_ref().is_some_and(|current| {
        current.user_msg_id == row.user_msg_id
            && (!super::super::NativeCleanup::matches_row(current, key, source)
                || current.started_at != row.started_at
                || current.turn_start_offset != row.turn_start_offset)
    }) {
        return Ok(None);
    }
    let Some(committed) = super::super::record_native_terminal(shared, row, disposition).await
    else {
        return Ok(None);
    };
    if *disposition != Disposition::Executed {
        return Ok(Some(committed));
    }
    if let Some(mailbox) = shared.mailbox_peek(key.channel_id) {
        let active = mailbox.snapshot().await;
        if active.active_user_message_id.map(|id| id.get()) == Some(row.user_msg_id)
            && !key.matches_episode_nonce(active.active_turn_nonce.as_deref())
        {
            return Ok(None);
        }
    }
    let applied = row.silent_turn
        || crate::services::discord::is_synthetic_headless_message_id_raw(row.user_msg_id)
        || crate::services::discord::turn_view_reconciler::note_intake_turn_completed_via_shared(
            shared,
            key.channel_id,
            MessageId::new(row.user_msg_id),
            row.born_generation,
            "native_input_turn_done",
        )
        .await;
    Ok(applied.then_some(committed))
}

/// [`record`] for a live result before its actor drive.
pub(in crate::services::discord::turn_finalizer) async fn record_live(
    shared: &Arc<SharedData>,
    settlement: &Settlement,
    work: &super::super::NativeCleanup,
) {
    if let Some((key, actor)) = &work.admission.cleanup
        && !settlement
            .extra
            .get("control_intent")
            .is_some_and(|intent| intent["clear"].is_object())
    {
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
            WatcherToolState::for_native_claude_run(read_opener_timestamp(
                &mut file, run.start, end,
            ))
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
        let binding = crate::services::discord::settings::resolve_role_binding(
            channel,
            row.channel_name.as_deref(),
        );
        let channel_text = row.channel_id.to_string();
        let persisted = crate::db::session_transcripts::persist_native_completion_db(
            pool,
            PersistSessionTranscript {
                turn_id: &turn_id,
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
            !isolated_run,
        )
        .instrument(crate::logging::pg_census::path(
            "native_completion.transcript",
        ))
        .await;
        if let Err(error) = persisted {
            tracing::warn!(%turn_id, %error, "native completion transcript not persisted");
        }
    }
    let owns_channel = !isolated && !isolated_run;
    let unprotected = row.replay_receipt_id.is_none() && !row.replay_rerun_blocked();
    if owns_channel && unprotected && actor.and_then(|actor| actor.replay_attempt()).is_none() {
        record_selector(shared, row, session).await;
    }
}
