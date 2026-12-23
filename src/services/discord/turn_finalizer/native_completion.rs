use crate::db::session_transcripts::{PersistSessionTranscript, SessionTranscriptEvent};
use crate::db::turns::TurnTokenUsage;
use crate::domain::provider::ProviderKind;
use crate::services::api_friction::{ApiFrictionExtraction, extract_api_friction_reports};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
use crate::services::discord::turn_finalizer::transcript_lines::{
    WatcherToolState, process_watcher_lines,
};
use crate::services::discord::{ChannelId, SharedData};
use crate::services::tui_input::human_frame::history::v2::Source;
use crate::services::tui_input::human_frame::history::v2::native::Disposition;
use crate::services::tui_o::writer::input_facts::native::Evidence;
use crate::services::tui_o::{
    shadow::{IDENTITY_VERSION, ShadowProvider, capture::MAX_PARTIAL_BYTES},
    writer::pieces::UnitDeriver,
};
use crate::services::turn_orchestrator::native_settlement::{Attempt, AttemptId, ReceiptKind};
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
    evidence: &Evidence,
    source: &Source,
    file: &std::fs::File,
) -> Result<CompletionPayload, String> {
    let (start, end) = evidence.range;
    let start = evidence
        .run
        .as_ref()
        .map_or(start, |run| run.start.max(start));
    if start > end {
        return Err("native completion range is not in the source".into());
    }
    let mut file = BufReader::new(file);
    let mut tools = match (source.provider.as_str(), &evidence.run) {
        ("codex", _) => {
            let mut tools = WatcherToolState::new();
            tools.set_provider(&ProviderKind::Codex);
            tools
        }
        ("claude", Some(run)) => {
            // The membership can follow the opener. Use its timestamp without widening replay.
            WatcherToolState::for_native_claude_run(
                read_opener_timestamp(&mut file, run.start, end),
                &source.session_id,
            )
        }
        ("claude", None) => WatcherToolState::new(),
        _ => return Err("unsupported native transcript provider".into()),
    };
    file.seek(SeekFrom::Start(start))
        .map_err(|e| e.to_string())?;
    let mut input = file.take(end - start);
    let mut state = crate::services::session_backend::StreamLineState::new();
    let mut body = String::new();
    let mut line = String::new();
    while input.limit() > 0 {
        line.clear();
        if input.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("native completion range read short".into());
        }
        if !line.ends_with('\n') {
            line.push('\n');
        }
        process_watcher_lines(&mut line, &mut state, &mut body, &mut tools);
    }
    tools.attach_native_claude_tools(&source.transcript);
    Ok(CompletionPayload {
        body,
        events: tools.transcript_events,
        usage: TurnTokenUsage {
            input_tokens: state.accum_input_tokens,
            cache_create_tokens: state.accum_cache_create_tokens,
            cache_read_tokens: state.accum_cache_read_tokens,
            output_tokens: state.accum_output_tokens,
        },
    })
}

fn read_opener_timestamp(
    file: &mut BufReader<&std::fs::File>,
    start: u64,
    end: u64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut line = Vec::new();
    file.take(end - start).read_until(b'\n', &mut line).ok()?;
    claude_transcript_line_timestamp(&serde_json::from_slice(&line).ok()?)
}

/// The run's own session becomes the channel's stored and cached provider selector; a channel
/// cleared since the turn began stays empty.
async fn record_selector(
    shared: &Arc<SharedData>,
    turn: &ExecutionContext,
    session: &str,
    generation: Option<u64>,
    started: chrono::DateTime<chrono::Utc>,
) -> bool {
    // A pane that already left this session keeps the one it runs now.
    let rotated = turn
        .tmux_session_name
        .as_deref()
        .filter(|_| shared.provider == ProviderKind::Claude)
        .and_then(crate::services::tui_prompt_dedupe::claude_session_rotation_for_tmux)
        .filter(|rotation| rotation.left_session_ids.iter().any(|left| left == session))
        .map(|rotation| rotation.new_session_id);
    let session = rotated.as_deref().unwrap_or(session);
    let channel = ChannelId::new(turn.channel_id);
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
    if let (Some(pool), Some(key)) = (shared.pg_pool.as_ref(), turn.session_key.as_deref()) {
        let store = crate::db::dispatched_sessions::rotation_selector::store_provider_selector_pg;
        match store(pool, key, session, &turn.channel_id.to_string(), started)
            .instrument(crate::logging::pg_census::path(
                "native_completion.selector",
            ))
            .await
        {
            Ok(true) => {}
            Ok(false) => return false,
            Err(error) => {
                tracing::warn!(channel_id = turn.channel_id, %error, "native selector not stored")
            }
        }
    }
    let mut data = shared.core.lock().await;
    if let Some(live) = data.sessions.get_mut(&channel).filter(|live| current(live)) {
        live.restore_provider_session(Some(session.to_string()));
    }
    true
}

fn transcript_entry<'a>(
    turn: &'a ExecutionContext,
    body: &'a str,
    events: &'a [SessionTranscriptEvent],
    turn_id: &'a str,
    channel_text: &'a str,
    agent_id: Option<&'a str>,
) -> PersistSessionTranscript<'a> {
    PersistSessionTranscript {
        turn_id,
        session_key: turn.session_key.as_deref(),
        channel_id: Some(channel_text),
        agent_id,
        provider: Some(turn.provider.as_str()),
        dispatch_id: None,
        user_message: &turn.user_text,
        assistant_message: body,
        events,
        duration_ms: crate::services::discord::metrics::recovered_turn_duration_ms(Some(
            turn.started_at.as_str(),
        )),
        turn_started_at_millis: crate::db::session_transcripts::discord_message_started_at_millis(
            Some(MessageId::new(turn.user_msg_id)),
        ),
    }
}

#[derive(Default, serde::Serialize)]
pub(in crate::services::discord::turn_finalizer) struct CompletionPayload {
    body: String,
    events: Vec<SessionTranscriptEvent>,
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
        let (start, end) = evidence.range;
        let earliest = evidence
            .run
            .as_ref()
            .map_or(start, |run| run.start.min(start));
        if end.saturating_sub(earliest) > MAX_PARTIAL_BYTES as u64 {
            return Err("native completion exceeds capture budget".into());
        }
        let file = std::fs::File::open(&source.transcript).map_err(|error| error.to_string())?;
        let stamp = capture_stamp(source, &file)?;
        if stamp.len < end {
            return Err("native completion range is not in the source".into());
        }
        let payload = read_run(evidence, source, &file)?;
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
        turn: &ExecutionContext,
        owner: Option<(&ChannelOwner, &AttemptId)>,
        expected: Option<&crate::db::session_transcripts::NativeTranscriptRevision>,
        session_id: &str,
    ) -> Result<(), String> {
        use crate::db::session_transcripts::{
            NativeTranscriptWrite, persist_native_completion_cas_db,
        };
        let channel = ChannelId::new(turn.channel_id);
        let turn_id = crate::db::turns::discord_turn_id(turn.channel_id, turn.user_msg_id);
        let (foreign, routine) = completion_scope(shared, turn, &turn_id)
            .instrument(crate::logging::pg_census::path("native_completion.scope"))
            .await;
        let channel_text = turn.channel_id.to_string();
        let binding = crate::services::discord::settings::resolve_role_binding(
            channel,
            turn.channel_name.as_deref(),
        );
        let friction = extract_api_friction_reports(&self.body);
        let body = if friction.reports.is_empty() {
            &self.body
        } else {
            &friction.cleaned_response
        };
        if !body.trim().is_empty() && (routine || !foreign) {
            let expected = expected.ok_or("native transcript revision not captured")?;
            let entry = transcript_entry(
                turn,
                body,
                &self.events,
                &turn_id,
                &channel_text,
                binding.as_ref().map(|b| b.role_id.as_str()),
            );
            if persist_native_completion_cas_db(shared.pg_pool.as_ref(), entry, true, expected)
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
        let actor = match shared.mailbox_peek(channel) {
            Some(mailbox) => {
                let current = mailbox
                    .try_snapshot()
                    .await
                    .map_err(|error| format!("{error:?}"))?;
                current.cancel_token.filter(|token| {
                    current.active_user_message_id == Some(MessageId::new(turn.user_msg_id))
                        && current.active_turn_nonce == turn.turn_nonce
                        && token.turn_nonce() == turn.turn_nonce.as_deref()
                })
            }
            None => None,
        };
        complete_metadata(
            shared,
            turn,
            session_id,
            self,
            friction,
            actor.as_deref(),
            foreign,
            owner,
        )
        .await;
        Ok(())
    }
}

async fn completion_scope(
    shared: &Arc<SharedData>,
    turn: &ExecutionContext,
    turn_id: &str,
) -> (bool, bool) {
    use crate::services::discord::adk_session::build_adk_session_key;
    use crate::services::discord::session_locator::owns_completion_key;
    let key = turn.session_key.as_deref();
    let provider = &shared.provider;
    let owned = match (key, &shared.pg_pool) {
        (Some(key), Some(pool)) => {
            owns_completion_key(pool, &shared.token_hash, provider, turn.channel_id, key).await
        }
        _ => Ok(None),
    };
    let foreign = match owned {
        Ok(None) => {
            let channel = ChannelId::new(turn.channel_id);
            let canonical = build_adk_session_key(shared, channel, provider, None).await;
            key.is_some_and(|key| canonical.as_deref() != Some(key))
        }
        Ok(Some(owned)) => !owned,
        Err(_) => true,
    };
    let routine = foreign
        && crate::db::session_transcripts::routine_attempt_owns_turn_pg(
            shared.pg_pool.as_ref(),
            turn_id,
            &turn.channel_id.to_string(),
        )
        .await;
    (foreign, routine)
}

async fn complete_metadata(
    shared: &Arc<SharedData>,
    turn: &ExecutionContext,
    session: &str,
    payload: &CompletionPayload,
    friction: ApiFrictionExtraction,
    actor: Option<&CancelToken>,
    foreign: bool,
    exact: Option<(&ChannelOwner, &AttemptId)>,
) {
    if foreign {
        return;
    }
    let started = *MessageId::new(turn.user_msg_id).created_at();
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
    let current = record_selector(shared, turn, session, None, started).await;
    drop(store);
    if current {
        writer_completion::record_metadata(
            shared,
            turn,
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
    turn: &ExecutionContext,
    selector: Option<&str>,
    generation: Option<u64>,
    started: chrono::DateTime<chrono::Utc>,
    usage: TurnTokenUsage,
    body: &str,
) {
    if let Some(session) = selector
        && !record_selector(shared, turn, session, generation, started).await
    {
        return;
    }
    writer_completion::record_metadata(
        shared,
        turn,
        selector,
        usage,
        extract_api_friction_reports(body),
        &[],
        true,
    )
    .await;
}
