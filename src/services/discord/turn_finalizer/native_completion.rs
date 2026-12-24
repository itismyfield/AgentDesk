use crate::db::session_transcripts::{
    NativeTranscriptRevision, NativeTranscriptWrite, PersistSessionTranscript,
    SessionTranscriptEvent, persist_native_completion_cas_db, persist_ticketless_run_pg,
};
use crate::db::turns::TurnTokenUsage;
use crate::domain::provider::ProviderKind;
use crate::services::api_friction::{ApiFrictionExtraction, extract_api_friction_reports};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use crate::services::discord::adk_session::build_namespaced_session_key;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::discord::outbound::completed_turn_ledger::o_pending;
use crate::services::discord::session_locator::channel_key;
use crate::services::discord::settings::resolve_role_binding;
use crate::services::discord::turn_finalizer::transcript_lines::{
    WatcherToolState, process_watcher_lines,
};
#[cfg(any(test, feature = "test-support"))]
use crate::services::discord::turn_finalizer::{TurnKey, terminal_handler::native_row_matches};
use crate::services::discord::{ChannelId, SharedData};
use crate::services::tui_input::human_frame::history::v2::Source;
#[cfg(any(test, feature = "test-support"))]
use crate::services::tui_input::human_frame::history::v2::native::Settlement;
use crate::services::tui_input::human_frame::history::v2::native::{Disposition, Ticket};
use crate::services::tui_o::writer::input_facts::native::{Evidence, classify, typed};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_o::{
    shadow::{
        IDENTITY_VERSION, ShadowProvider,
        capture::{MAX_CAPTURED_ROW_BYTES, MAX_PARTIAL_BYTES},
    },
    writer::pieces::UnitDeriver,
};
use crate::services::turn_orchestrator::native_settlement::{Attempt, AttemptId, ReceiptKind};
use crate::utils::format::safe_truncate;
use adk_runtime::services::provider::CancelToken;
use poise::serenity_prelude::MessageId;
use std::sync::Arc;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
};
use tracing::Instrument;

use super::native_terminal::{stamp as capture_stamp, still_holds};

#[path = "writer_completion.rs"]
mod writer_completion;
pub use writer_completion::post_terminal_idle;

/// Records an executed primary's completion once its result is durable and before its row CAS.
/// A missing or replaced row, or an unreadable run, ends the step without records.
#[cfg(any(test, feature = "test-support"))]
pub async fn record(
    shared: &Arc<SharedData>,
    settlement: &Settlement,
    evidence: &Evidence,
    key: TurnKey,
    captured: Option<&InflightTurnState>,
    _actor: Option<&CancelToken>,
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
    if !native_row_matches(&row, key, source)
        || row.started_at != captured.started_at
        || row.turn_start_offset != captured.turn_start_offset
        || row.user_msg_id == 0
    {
        return;
    }
    if row.channel_id != evidence.ticket.channel_id
        || row.user_msg_id != episode.user_message_id
        || row.born_generation != episode.generation
        || row.turn_nonce.as_deref() != Some(episode.turn_nonce.as_str())
        || saved.range != Some([evidence.range.0, evidence.range.1])
    {
        return;
    }
    let (Some(pool), Ok(payload)) = (
        shared.pg_pool.as_ref(),
        CompletionPayload::capture(evidence),
    ) else {
        return;
    };
    let turn_id = crate::db::turns::discord_turn_id(row.channel_id, row.user_msg_id);
    let Ok(revision) = crate::db::session_transcripts::capture_native_transcript_revision(
        pool,
        &turn_id,
        &row.channel_id.to_string(),
    )
    .await
    else {
        return;
    };
    let _ = payload
        .persist_exact(
            shared,
            TranscriptSubject::Episode(&row, None, &source.session_id),
            Some(&revision),
        )
        .await;
}

pub(in crate::services::discord::turn_finalizer) fn classifier_refusal(
    owner: &Attempt,
    evidence: &Evidence,
    refusal: Option<[u64; 2]>,
) -> Result<Option<String>, String> {
    let (Some(source), Some(member), Some((start, member_end))) = (
        evidence.ticket.source.as_ref(),
        evidence.membership_row.as_deref(),
        evidence.membership_range,
    ) else {
        return Ok(None);
    };
    let [refusal_start, end] = refusal.unwrap_or([member_end, evidence.range.1]);
    if source.provider != "claude"
        || start >= member_end
        || refusal_start < member_end
        || refusal_start >= end
        || end > evidence.range.1
        || !matches!(
            evidence.disposition,
            Disposition::Cancelled | Disposition::Executed
        )
    {
        return Ok(None);
    }
    let Some(row) = owner
        .phase
        .receipts()
        .and_then(|rows| rows.get(&ReceiptKind::User))
    else {
        return Ok(None);
    };
    if row.row != start
        || row.end != member_end
        || row.source.ino != source.file[1]
        || source.transcript.to_str() != Some(row.source.path.as_str())
        || source
            .transcript
            .components()
            .any(|part| part.as_os_str() == "subagents")
    {
        return Ok(None);
    }
    let mut file = File::open(&source.transcript).map_err(|error| error.to_string())?;
    let stamp = capture_stamp(source, &file)?;
    if [stamp.dev, stamp.ino] != source.file || stamp.len < end {
        return Err("native classifier range is not in the source".into());
    }
    file.seek(SeekFrom::Start(start))
        .map_err(|error| error.to_string())?;
    let mut deriver = UnitDeriver::new(evidence.ticket.channel_id, ShadowProvider::Claude);
    let mut offset = start;
    let mut bytes = Vec::new();
    let mut reader = BufReader::new(file).take(end - start);
    while reader.limit() > 0 {
        bytes.clear();
        let count = reader
            .by_ref()
            .take(MAX_PARTIAL_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|error| error.to_string())?;
        if count == 0 || count > MAX_PARTIAL_BYTES {
            return Err("native classifier record unavailable".into());
        }
        let next = offset + count as u64;
        let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        if (offset == start && line.iter().all(u8::is_ascii_whitespace)) || !bytes.ends_with(b"\n")
        {
            return Ok(None);
        }
        if !line.iter().all(u8::is_ascii_whitespace) {
            let value: serde_json::Value =
                serde_json::from_slice(line).map_err(|error| error.to_string())?;
            if value["sessionId"]
                .as_str()
                .is_some_and(|id| id != source.session_id)
                || (offset == start
                    && (next != member_end || value["uuid"].as_str() != Some(member)))
            {
                return Ok(None);
            }
            let refused = deriver
                .classifier_target(&value, IDENTITY_VERSION)
                .as_deref()
                == Some(member);
            if refusal == Some([offset, next])
                || (refusal.is_none() && offset >= member_end && refused)
            {
                if !still_holds(source, reader.get_ref().get_ref(), &stamp)? {
                    return Err("native classifier source changed".into());
                }
                return Ok(refused.then(|| format!("{member}#safety_classifier")));
            }
        }
        offset = next;
    }
    Ok(None)
}

/// The body and events of the run alone: from its opener (never an earlier enqueue) to its closer.
fn read_run(
    source: &Source,
    run: Option<u64>,
    (start, end): (u64, u64),
    file: &std::fs::File,
) -> Result<CompletionPayload, String> {
    let start = run.map_or(start, |run| run.max(start));
    if start > end {
        return Err("native completion range is not in the source".into());
    }
    let mut file = BufReader::new(file);
    let opener = run.and_then(|run| read_opener(&mut file, run, end));
    let mut record_ids: Vec<String> = opener
        .iter()
        .filter(|_| run == Some(start))
        .filter_map(record_id)
        .collect();
    let mut tools = match (source.provider.as_str(), run) {
        ("codex", _) => WatcherToolState::for_native_codex_run(opener.as_ref()),
        ("claude", Some(_)) => WatcherToolState::for_native_claude_run(
            opener.as_ref().and_then(claude_transcript_line_timestamp),
            &source.session_id,
        ),
        ("claude", None) => WatcherToolState::new(),
        _ => return Err("unsupported native transcript provider".into()),
    };
    file.seek(SeekFrom::Start(start))
        .map_err(|e| e.to_string())?;
    let mut input = file.take(end - start);
    let mut state = crate::services::session_backend::StreamLineState::new();
    let mut body = String::new();
    let mut line = String::new();
    let mut kept = 0;
    while input.limit() > 0 {
        line.clear();
        let mut row = input.by_ref().take(MAX_CAPTURED_ROW_BYTES as u64);
        if row.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("native completion range read short".into());
        }
        if !line.ends_with('\n') {
            line.push('\n');
        }
        record_ids.extend(typed_record_id(&line));
        let seen = tools.transcript_events.len();
        process_watcher_lines(&mut line, &mut state, &mut body, &mut tools);
        safe_truncate(&mut body, MAX_PARTIAL_BYTES);
        for event in &mut tools.transcript_events[seen..] {
            safe_truncate(&mut event.content, MAX_PARTIAL_BYTES - kept);
            event.content.shrink_to_fit();
            kept += event.content.len();
        }
    }
    let closed_at = tools.native_claude_through();
    tools.attach_native_claude_tools(&source.transcript);
    Ok(CompletionPayload {
        body,
        input: None,
        closed_at,
        record_ids,
        events: tools.transcript_events,
        usage: TurnTokenUsage {
            input_tokens: state.accum_input_tokens,
            cache_create_tokens: state.accum_cache_create_tokens,
            cache_read_tokens: state.accum_cache_read_tokens,
            output_tokens: state.accum_output_tokens,
        },
        verified: true,
    })
}

fn record_id(row: &serde_json::Value) -> Option<String> {
    row["uuid"].as_str().map(str::to_owned)
}

fn typed_record_id(line: &str) -> Option<String> {
    let row = serde_json::from_str(line).ok()?;
    typed(&classify(&row)?, &row).and_then(|_| record_id(&row))
}

fn read_opener(
    file: &mut BufReader<&std::fs::File>,
    start: u64,
    end: u64,
) -> Option<serde_json::Value> {
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut line = Vec::new();
    file.take(end - start).read_until(b'\n', &mut line).ok()?;
    serde_json::from_slice(&line).ok()
}

pub(in crate::services::discord::turn_finalizer) async fn persist_ticketless(
    shared: &SharedData,
    pool: &sqlx::PgPool,
    channel: u64,
    origin: &NoticeOrigin,
    range: (u64, u64),
) -> Result<(), String> {
    let id = &origin.record.source;
    let source = Source {
        target: serde_json::Value::Null,
        provider: ProviderKind::Claude.as_str().into(),
        session_id: id.session_id.clone(),
        transcript: id.path.clone(),
        file: [id.dev, id.ino],
        offset: range.0,
        binding_watermark: None,
    };
    let read = tokio::task::spawn_blocking(move || {
        let file = File::open(&source.transcript).map_err(|error| error.to_string())?;
        let opener = read_opener(&mut BufReader::new(&file), range.0, range.1)
            .ok_or("ticketless run opener unavailable")?;
        let payload = CompletionPayload::capture_range(&source, Some(range.0), range, None)?;
        Ok::<_, String>((opener, payload))
    });
    let (opener, payload) = read.await.map_err(|e| e.to_string())??;
    let (Some(uuid), Some(closed_at)) = (opener["uuid"].as_str(), payload.closed_at) else {
        return Ok(());
    };
    let body = extract_api_friction_reports(&payload.body).cleaned_response;
    let input = classify(&opener).filter(|_| !payload.events.is_empty());
    let input = input.as_ref().and_then(|input| typed(input, &opener));
    let (provider, hash) = (&shared.provider, &shared.token_hash);
    let preferred = build_namespaced_session_key(hash, provider, &origin.logical_session);
    let session_key = channel_key(shared, provider, channel, preferred)
        .await
        .ok_or("ticketless run session unavailable")?;
    let binding = resolve_role_binding(ChannelId::new(channel), None);
    let entry = PersistSessionTranscript {
        turn_id: &format!("claude-run:{channel}:{uuid}"),
        session_key: Some(&session_key),
        channel_id: Some(&channel.to_string()),
        agent_id: binding.as_ref().map(|b| b.role_id.as_str()),
        provider: Some(provider.as_str()),
        dispatch_id: None,
        user_message: input.unwrap_or_default(),
        assistant_message: &body,
        events: &payload.events,
        duration_ms: claude_transcript_line_timestamp(&opener)
            .map(|opened| (closed_at - opened).num_milliseconds()),
        turn_started_at_millis: None,
    };
    persist_ticketless_run_pg(pool, entry, uuid, closed_at)
        .await
        .map_err(|error| error.to_string())
}

/// The run's own session becomes the channel's stored and cached provider selector, as a bridge
/// turn end leaves it; a channel cleared since the turn began stays empty.
async fn record_selector(
    shared: &Arc<SharedData>,
    row: &InflightTurnState,
    session: &str,
    generation: Option<u64>,
    started: chrono::DateTime<chrono::Utc>,
) -> bool {
    // A pane that already left this session keeps the one it runs now.
    let rotated = row
        .tmux_session_name
        .as_deref()
        .filter(|_| shared.provider == ProviderKind::Claude)
        .and_then(crate::services::tui_prompt_dedupe::claude_session_rotation_for_tmux)
        .filter(|rotation| rotation.left_session_ids.iter().any(|left| left == session))
        .map(|rotation| rotation.new_session_id);
    let session = rotated.as_deref().unwrap_or(session);
    let channel = ChannelId::new(row.channel_id);
    let current = |live: &crate::services::discord::DiscordSession| {
        !live.cleared && generation.is_none_or(|expected| live.selector_generation == expected)
    };
    if shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .is_some_and(|live| !current(live))
    {
        return false;
    }
    if let (Some(pool), Some(key)) = (shared.pg_pool.as_ref(), row.session_key.as_deref()) {
        let store = crate::db::dispatched_sessions::rotation_selector::store_provider_selector_pg;
        match store(pool, key, session, &row.channel_id.to_string(), started)
            .instrument(crate::logging::pg_census::path(
                "native_completion.selector",
            ))
            .await
        {
            Ok(true) => {}
            Ok(false) => return false,
            Err(error) => {
                tracing::warn!(channel_id = row.channel_id, %error, "native selector not stored")
            }
        }
    }
    let mut data = shared.core.lock().await;
    if let Some(live) = data.sessions.get_mut(&channel).filter(|live| current(live)) {
        live.restore_provider_session(Some(session.to_string()));
    }
    true
}

#[derive(Clone, Copy)]
pub(in crate::services::discord::turn_finalizer) enum TranscriptSubject<'a> {
    Episode(
        &'a InflightTurnState,
        Option<(&'a ChannelOwner, &'a AttemptId)>,
        &'a str,
    ),
    Input(&'a Ticket),
}

#[derive(Default, serde::Serialize)]
pub(in crate::services::discord::turn_finalizer) struct CompletionPayload {
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<String>,
    events: Vec<SessionTranscriptEvent>,
    #[serde(skip)]
    closed_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip)]
    record_ids: Vec<String>,
    #[serde(skip)]
    verified: bool,
    #[serde(skip)]
    pub(in crate::services::discord::turn_finalizer) usage: TurnTokenUsage,
}

impl CompletionPayload {
    pub(in crate::services::discord::turn_finalizer) fn capture(
        evidence: &Evidence,
    ) -> Result<Self, String> {
        let source = evidence
            .ticket
            .source
            .as_ref()
            .ok_or("missing native completion source")?;
        let run = evidence.run.as_ref().map(|run| run.start);
        let (start, closer) = evidence.range;
        let end = evidence.transcript_end.unwrap_or(closer);
        let input = evidence.transcript_end.and(evidence.membership_range);
        let earliest = run
            .into_iter()
            .chain(input.map(|range| range.0))
            .fold(start, u64::min);
        if end > closer || end < start {
            return Err("native transcript segment exceeds its evidence".into());
        }
        if end.saturating_sub(earliest) > MAX_PARTIAL_BYTES as u64 {
            return Err("native completion exceeds capture budget".into());
        }
        let mut payload = Self::capture_range(source, run, (start, end), input)?;
        payload.record_ids.extend(evidence.membership_row.clone());
        Ok(payload)
    }

    fn capture_range(
        source: &Source,
        run: Option<u64>,
        (start, end): (u64, u64),
        member: Option<(u64, u64)>,
    ) -> Result<Self, String> {
        let file = std::fs::File::open(&source.transcript).map_err(|error| error.to_string())?;
        let stamp = capture_stamp(source, &file)?;
        if stamp.len < end {
            return Err("native completion range is not in the source".into());
        }
        let mut payload = read_run(source, run, (start, end), &file)?;
        if let Some((from, to)) = member {
            payload.input = read_opener(&mut BufReader::new(&file), from, to)
                .as_ref()
                .and_then(crate::services::tui_o::writer::input_facts::native::receipt_input);
        }
        if !still_holds(source, &file, &stamp)? {
            return Err("native completion source changed during capture".into());
        }
        Ok(payload)
    }

    fn digest(&self) -> Result<String, String> {
        let mut hash = blake3::Hasher::new();
        serde_json::to_writer(&mut hash, self).map_err(|error| error.to_string())?;
        Ok(hash.finalize().to_hex().to_string())
    }

    pub(in crate::services::discord::turn_finalizer) fn capture_digest(
        evidence: &Evidence,
    ) -> Option<String> {
        Self::capture(evidence).and_then(|payload| payload.digest())
            .map_err(|error| tracing::warn!(channel_id = evidence.ticket.channel_id, %error, "native completion transcript unavailable"))
            .ok()
    }

    pub(in crate::services::discord::turn_finalizer) async fn replay(
        evidence: Evidence,
        digest: Option<String>,
    ) -> Self {
        let Some(digest) = digest else {
            return Self::default();
        };
        let channel = evidence.ticket.channel_id;
        match tokio::task::spawn_blocking(move || {
            let transcript = Self::capture(&evidence)?;
            if transcript.digest()? != digest {
                return Err("native completion transcript changed".into());
            }
            Ok(transcript)
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|result| result)
        {
            Ok(transcript) => transcript,
            Err(error) => {
                tracing::warn!(channel_id = channel, %error, "native completion transcript omitted");
                Self::default()
            }
        }
    }

    pub(in crate::services::discord::turn_finalizer) async fn persist_exact(
        &self,
        shared: &Arc<SharedData>,
        subject: TranscriptSubject<'_>,
        expected: Option<&NativeTranscriptRevision>,
    ) -> Result<(), String> {
        let (channel_id, message, row) = match subject {
            TranscriptSubject::Episode(row, _, _) => (row.channel_id, row.user_msg_id, Some(row)),
            TranscriptSubject::Input(ticket) => (
                ticket.channel_id,
                ticket.key.primary().ok_or("native input message missing")?,
                None,
            ),
        };
        let channel = ChannelId::new(channel_id);
        let channel_text = channel_id.to_string();
        let turn_id = crate::db::turns::discord_turn_id(channel_id, message);
        let friction = extract_api_friction_reports(&self.body);
        let body = if friction.reports.is_empty() {
            &self.body
        } else {
            &friction.cleaned_response
        };
        let key;
        let (session_key, keep, channel_context, isolated) = match subject {
            TranscriptSubject::Episode(row, _, _) => {
                let (isolated, routine) =
                    crate::services::discord::turn_bridge::native_completion_scope(
                        shared, channel, &turn_id, row,
                    )
                    .instrument(crate::logging::pg_census::path("native_completion.scope"))
                    .await;
                (
                    row.session_key.as_deref(),
                    routine || !isolated,
                    !row.routine_presentation.isolated_run(),
                    isolated,
                )
            }
            TranscriptSubject::Input(ticket) => {
                if !self.verified || body.trim().is_empty() {
                    return Ok(());
                }
                let provider = &shared.provider;
                let logical = ticket.key.owner().ok_or("native input session missing")?;
                key = channel_key(
                    shared,
                    provider,
                    channel_id,
                    build_namespaced_session_key(&shared.token_hash, provider, logical),
                )
                .await
                .ok_or("native input session unavailable")?;
                (Some(key.as_str()), true, false, true)
            }
        };
        if keep && !body.trim().is_empty() {
            let binding =
                resolve_role_binding(channel, row.and_then(|r| r.channel_name.as_deref()));
            let entry = PersistSessionTranscript {
                turn_id: &turn_id,
                session_key,
                channel_id: Some(&channel_text),
                agent_id: binding.as_ref().map(|b| b.role_id.as_str()),
                provider: Some(
                    row.map_or_else(|| shared.provider.as_str(), |r| r.provider.as_str()),
                ),
                dispatch_id: row.and_then(|r| r.dispatch_id.as_deref()),
                user_message: row.map_or(self.input.as_deref().unwrap_or_default(), |r| {
                    r.user_text.as_str()
                }),
                assistant_message: body,
                events: &self.events,
                duration_ms: row.and_then(|r| {
                    crate::services::discord::metrics::recovered_turn_duration_ms(Some(
                        &r.started_at,
                    ))
                }),
                turn_started_at_millis:
                    crate::db::session_transcripts::discord_message_started_at_millis(Some(
                        MessageId::new(message),
                    )),
            };
            if persist_native_completion_cas_db(
                shared.pg_pool.as_ref(),
                entry,
                &self.record_ids,
                channel_context,
                expected.ok_or("native transcript revision not captured")?,
            )
            .instrument(crate::logging::pg_census::path(
                "native_completion.transcript",
            ))
            .await
            .map_err(|error| error.to_string())?
                != NativeTranscriptWrite::Committed
            {
                return Err("native completion transcript revision changed".into());
            }
        }
        let TranscriptSubject::Episode(row, owner, session_id) = subject else {
            return Ok(());
        };
        if owner.is_none() {
            let projection =
                crate::services::discord::inflight::load_inflight_state_read_only_result(
                    &shared.provider,
                    row.channel_id,
                )?;
            if !projection.is_some_and(|current| {
                current.user_msg_id == row.user_msg_id
                    && current.born_generation == row.born_generation
                    && current.turn_nonce == row.turn_nonce
                    && current.same_native_execution(row)
                    && current.save_generation == row.save_generation
                    && current.updated_at == row.updated_at
            }) {
                return Ok(());
            }
            o_pending::mark_done(
                shared,
                row,
                MessageId::new(row.user_msg_id),
                "native_input_turn_done",
            )
            .await;
        }
        let actor = match shared.mailbox_peek(channel) {
            Some(mailbox) => {
                let current = mailbox
                    .try_snapshot()
                    .await
                    .map_err(|error| format!("{error:?}"))?;
                current.cancel_token.filter(|token| {
                    current.active_user_message_id == Some(MessageId::new(row.user_msg_id))
                        && current.active_turn_nonce == row.turn_nonce
                        && token.turn_nonce() == row.turn_nonce.as_deref()
                })
            }
            None => None,
        };
        complete_metadata(
            shared,
            row,
            session_id,
            self,
            friction,
            actor.as_deref(),
            isolated,
            owner,
        )
        .await;
        Ok(())
    }
}

async fn complete_metadata(
    shared: &Arc<SharedData>,
    row: &InflightTurnState,
    session: &str,
    payload: &CompletionPayload,
    friction: ApiFrictionExtraction,
    actor: Option<&CancelToken>,
    isolated: bool,
    exact: Option<(&ChannelOwner, &AttemptId)>,
) {
    let pool = shared.pg_pool.as_ref();
    let answered = !payload.verified || !payload.body.trim().is_empty();
    let isolated_run = row.routine_presentation.isolated_run();
    let dispatch = row.dispatch_id.as_deref().filter(|_| answered);
    let owns_channel = !isolated && !isolated_run;
    let unprotected = row.replay_receipt_id.is_none() && !row.replay_rerun_blocked();
    let ordinary = if dispatch.is_none() {
        owns_channel && unprotected && actor.and_then(|actor| actor.replay_attempt()).is_none()
    } else {
        match actor {
            Some(actor) => {
                !crate::services::discord::turn_bridge::should_suppress_headless_delivery_for_cancel(
                    Some(actor),
                ) && crate::services::discord::replay_policy::ordinary_outcome(pool, actor, row)
                    .await
            }
            None => unprotected,
        }
    };
    if !ordinary || !owns_channel {
        return;
    }
    let started = *MessageId::new(row.user_msg_id).created_at();
    let store = match exact {
        Some((owner, attempt)) => {
            let store = owner.lock().await;
            if store.settlement().clear_fence().is_some_and(|clear| {
                clear
                    .fence()
                    .episode
                    .as_ref()
                    .is_some_and(|episode| &episode.attempt == attempt)
            }) {
                return;
            }
            Some(store)
        }
        None => None,
    };
    let current = record_selector(shared, row, session, None, started).await;
    drop(store);
    if current {
        writer_completion::record_metadata(
            shared,
            row,
            Some(session),
            payload.usage,
            friction,
            &payload.events,
            actor.is_some(),
        )
        .await;
    }
}

pub async fn finish_unowned(
    shared: &Arc<SharedData>,
    row: &InflightTurnState,
    selector: Option<&str>,
    generation: Option<u64>,
    started: chrono::DateTime<chrono::Utc>,
    usage: TurnTokenUsage,
    body: &str,
) {
    if let Some(session) = selector
        && !record_selector(shared, row, session, generation, started).await
    {
        return;
    }
    writer_completion::record_metadata(
        shared,
        row,
        selector,
        usage,
        extract_api_friction_reports(body),
        &[],
        true,
    )
    .await;
}
