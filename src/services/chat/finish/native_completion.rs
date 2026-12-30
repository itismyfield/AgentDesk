use crate::db::session_transcripts::{
    PersistSessionTranscript, SessionTranscriptEvent, SessionTranscriptEventKind as Kind,
    begin_ticketless_run_pg,
};
use crate::db::turns::{TerminalOutcome, TurnTokenUsage, completed_duration_ms};
use crate::domain::ids::MessageId;
use crate::domain::provider::ProviderKind;
use crate::services::api_friction::{
    ApiFrictionRecordContext, capture_api_friction_reports, extract_api_friction_reports,
    extract_turn_reports, store_api_friction_reports,
};
use crate::services::chat::adk_session::build_namespaced_session_key;
use crate::services::chat::finish::execution_context::ExecutionContext;
use crate::services::chat::finish::transcript_lines::{WatcherToolState, process_watcher_lines};
use crate::services::chat::native_owners::ChannelOwner;
use crate::services::chat::session_locator::channel_key;
use crate::services::chat::{ChannelId, SharedData};
use crate::services::claude_tui::transcript_tail::claude_transcript_line_timestamp;
use crate::services::tui_input::human_frame::history::v2::Source;
use crate::services::tui_input::human_frame::history::v2::native::Disposition;
use crate::services::tui_o::writer::input_facts::native::{self, Evidence, classify, typed};
use crate::services::tui_o::writer::input_notices::{NoticeOrigin, has_input_notice};
use crate::services::tui_o::{
    shadow::{
        IDENTITY_VERSION, ShadowProvider,
        capture::{MAX_CAPTURED_ROW_BYTES, MAX_PARTIAL_BYTES},
    },
    writer::pieces::UnitDeriver,
};
use crate::services::turn_orchestrator::native_settlement::{Attempt, AttemptId, ReceiptKind};
use crate::utils::format::safe_truncate;
use std::sync::Arc;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
};
use tracing::Instrument;

use super::native_terminal::{stamp as capture_stamp, still_holds};

use crate::services::chat::finish::terminal_handler::writer_completion;
pub use writer_completion::{
    measure_completion, note_last_turn, post_terminal_idle, record_completion, record_effects,
    turn_role,
};

pub(in crate::services::chat::finish) fn classifier_refusal(
    owner: &Attempt,
    evidence: &Evidence,
) -> Result<Option<String>, String> {
    let (Some(source), Some(member), Some((start, member_end))) = (
        evidence.ticket.source.as_ref(),
        evidence.membership_row.as_deref(),
        evidence.membership_range,
    ) else {
        return Ok(None);
    };
    let end = evidence.range.1;
    if source.provider != "claude"
        || start >= member_end
        || member_end >= end
        || !matches!(
            evidence.disposition,
            Disposition::Cancelled | Disposition::Executed | Disposition::Failed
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
            if refused && offset >= member_end {
                if !still_holds(source, reader.get_ref().get_ref(), &stamp)? {
                    return Err("native classifier source changed".into());
                }
                return Ok(Some(format!("{member}#safety_classifier")));
            }
        }
        offset = next;
    }
    Ok(None)
}

fn read_run(
    source: &Source,
    run: Option<u64>,
    (start, end): (u64, u64),
    file: &std::fs::File,
    ticketless: bool,
) -> Result<CompletionPayload, String> {
    let start = run.map_or(start, |run| run.max(start));
    let mut fold = RunFold::open(source, run, (start, end), file)?;
    let terminal = fold.read((start, end), file)?;
    let closed_at = if ticketless && !fold.codex {
        fold.tools.native_claude_through()
    } else {
        terminal.as_ref().and_then(claude_transcript_line_timestamp)
    };
    let codex_started = fold.tools.native_codex_started_at();
    fold.tools.attach_native_claude_tools(&source.transcript);
    for span in fold.tools.open_commands {
        fold.tools.transcript_events.push(SessionTranscriptEvent {
            tool_name: Some("CommandExecution".into()),
            span_id: Some(span),
            status: Some("running".into()),
            ..SessionTranscriptEvent::new(Kind::Task)
        });
    }
    if let Some(nonce) = source.target["execution_nonce"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        for event in &mut fold.tools.transcript_events {
            if event.kind == Kind::Task {
                event.execution_id =
                    Some(crate::domain::outbound::key::outbound_full_fingerprint(&[
                        nonce,
                    ]));
            }
        }
    }
    Ok(CompletionPayload {
        body: fold.body,
        local_command_parent: terminal.as_ref().and_then(native::local_command_parent),
        source_digest: Some(fold.digest.finalize().to_hex().to_string()),
        closed_at,
        codex_started,
        record_ids: fold.record_ids,
        events: fold.tools.transcript_events,
        usage: TurnTokenUsage {
            input_tokens: fold.state.accum_input_tokens,
            cache_create_tokens: fold.state.accum_cache_create_tokens,
            cache_read_tokens: fold.state.accum_cache_read_tokens,
            output_tokens: fold.state.accum_output_tokens,
        },
    })
}

pub(in crate::services::chat::finish) struct RunFold {
    opener: u64,
    codex: bool,
    tools: WatcherToolState,
    state: crate::services::session_backend::StreamLineState,
    body: String,
    kept: usize,
    record_ids: Vec<String>,
    digest: blake3::Hasher,
}

impl RunFold {
    pub(in crate::services::chat::finish) fn open(
        source: &Source,
        run: Option<u64>,
        (start, end): (u64, u64),
        file: &File,
    ) -> Result<Self, String> {
        if start > end {
            return Err("native completion range is not in the source".into());
        }
        let mut file = BufReader::new(file);
        let opener = run.and_then(|run| read_opener(&mut file, run, end));
        let record_ids = opener
            .iter()
            .filter(|_| run == Some(start))
            .filter_map(record_id)
            .collect();
        let tools = match (source.provider.as_str(), run) {
            ("codex", _) => {
                let mut tools = WatcherToolState::for_native_codex_run(opener.as_ref());
                if let Some(run) = run {
                    file.seek(SeekFrom::Start(run)).map_err(|e| e.to_string())?;
                    tools.observe_native_codex_head(file.by_ref().take(start - run))?;
                }
                tools
            }
            ("claude", Some(_)) => WatcherToolState::for_native_claude_run(
                opener.as_ref().and_then(claude_transcript_line_timestamp),
                &source.session_id,
            ),
            ("claude", None) => WatcherToolState::new(),
            _ => return Err("unsupported native transcript provider".into()),
        };
        Ok(Self {
            opener: run.unwrap_or(start),
            codex: source.provider == "codex",
            tools,
            state: crate::services::session_backend::StreamLineState::new(),
            body: String::new(),
            kept: 0,
            record_ids,
            digest: blake3::Hasher::new(),
        })
    }

    pub(in crate::services::chat::finish) fn read(
        &mut self,
        (start, end): (u64, u64),
        file: &File,
    ) -> Result<Option<serde_json::Value>, String> {
        let mut file = BufReader::new(file);
        file.seek(SeekFrom::Start(start))
            .map_err(|e| e.to_string())?;
        let mut input = file.take(end.saturating_sub(start));
        let mut line = String::new();
        while input.limit() > 0 {
            line.clear();
            let offset = end - input.limit();
            let mut row = input.by_ref().take(MAX_CAPTURED_ROW_BYTES as u64);
            if row.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
                return Err("native completion range read short".into());
            }
            self.digest.update(line.as_bytes());
            if let Ok(record) = serde_json::from_str(&line)
                && classify(&record).is_some_and(|input| typed(&input, &record).is_some())
            {
                if offset > self.opener {
                    self.tools.transcript_events.push(SessionTranscriptEvent {
                        summary: Some("추가 입력".into()),
                        ..SessionTranscriptEvent::new(Kind::User)
                    });
                }
                self.record_ids.extend(record_id(&record));
            }
            let seen = self.tools.transcript_events.len();
            process_watcher_lines(&line, &mut self.state, &mut self.body, &mut self.tools);
            safe_truncate(&mut self.body, MAX_PARTIAL_BYTES);
            for event in &mut self.tools.transcript_events[seen..] {
                safe_truncate(&mut event.content, MAX_PARTIAL_BYTES - self.kept);
                event.content.shrink_to_fit();
                self.kept += event.content.len();
            }
        }
        Ok(serde_json::from_str(&line).ok())
    }

    pub(in crate::services::chat::finish) fn holds(
        &self,
        (start, end): (u64, u64),
        mut file: &File,
    ) -> std::io::Result<bool> {
        let mut disk = blake3::Hasher::new();
        file.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut file.take(end - start), &mut disk)?;
        Ok(disk.finalize() == self.digest.finalize())
    }

    pub(in crate::services::chat::finish) fn size(&self) -> (usize, usize) {
        (self.tools.transcript_events.len(), self.body.len())
    }

    pub(in crate::services::chat::finish) fn events(&self) -> &[SessionTranscriptEvent] {
        &self.tools.transcript_events
    }

    pub(in crate::services::chat::finish) fn progress_text(&self) -> String {
        let rows: Vec<_> = self
            .events()
            .iter()
            .filter(|e| e.kind == Kind::Assistant && !e.is_error)
            .map(|e| e.content.as_str())
            .filter(|s| !s.trim().is_empty())
            .collect();
        if rows.len() < 2 {
            return self.answer();
        }
        extract_api_friction_reports(&rows.join("\n")).cleaned_response
    }

    pub(in crate::services::chat::finish) fn answer(&self) -> String {
        extract_api_friction_reports(&self.body).cleaned_response
    }
}

fn record_id(row: &serde_json::Value) -> Option<String> {
    row["uuid"].as_str().map(str::to_owned)
}

fn read_opener(
    file: &mut BufReader<&std::fs::File>,
    start: u64,
    end: u64,
) -> Option<serde_json::Value> {
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut line = Vec::new();
    file.take((end - start).min(MAX_CAPTURED_ROW_BYTES as u64))
        .read_until(b'\n', &mut line)
        .ok()?;
    serde_json::from_slice(&line).ok()
}

pub(in crate::services::chat::finish) async fn persist_ticketless(
    shared: &SharedData,
    pool: &sqlx::PgPool,
    channel: u64,
    origin: &NoticeOrigin,
    save: crate::domain::human_input::native_source::TranscriptRange,
) -> Result<(), String> {
    let range = (save.start, save.end);
    let id = &origin.record.source;
    let source = Source {
        origin: Source::origin(
            serde_json::json!({"execution_nonce":origin.execution_nonce}),
            shared.provider.as_str().into(),
            id.session_id.clone(),
            id.path.clone(),
        ),
        file: [id.dev, id.ino],
        offset: range.0,
        binding_watermark: None,
    };
    let read = tokio::task::spawn_blocking(move || {
        let file = File::open(&source.transcript).map_err(|error| error.to_string())?;
        let opener = read_opener(&mut BufReader::new(&file), range.0, range.1)
            .ok_or("ticketless run opener unavailable")?;
        let payload = CompletionPayload::capture_range(&source, Some(save.run), range, true)?;
        Ok::<_, String>((opener, payload))
    });
    let (opener, payload) = read.await.map_err(|e| e.to_string())??;
    let Some(closed_at) = payload.closed_at else {
        return Ok(());
    };
    let friction = extract_turn_reports(&payload.body, &payload.events);
    let (turn_id, uuid, input) = if let Some((message, row, nonce)) = save.discord {
        let input = native::receipt_input(&opener).ok_or("native transcript input unavailable")?;
        let input = match input
            .strip_prefix("[User: ")
            .and_then(|s| s.split_once(']'))
        {
            Some((header, tail))
                if !nonce.is_empty()
                    && crate::services::tui_input::human_frame::untagged(header).1 == nonce =>
            {
                tail.strip_prefix([' ', '\n']).unwrap_or(tail).to_owned()
            }
            _ => input,
        };
        (
            crate::db::turns::discord_turn_id(channel, message),
            row,
            input,
        )
    } else {
        let Some(uuid) = record_id(&opener) else {
            return Ok(());
        };
        let local = payload.local_command_parent.as_ref() == Some(&uuid);
        let input = classify(&opener)
            .filter(|_| !payload.events.is_empty() || (!local && has_input_notice(&opener)));
        let text = input.as_ref().and_then(|input| typed(input, &opener));
        let turn_id = format!("claude-run:{channel}:{uuid}");
        (turn_id, uuid, text.unwrap_or_default().to_owned())
    };
    let (provider, hash) = (&shared.provider, &shared.token_hash);
    let preferred = build_namespaced_session_key(hash, provider, &origin.logical_session);
    let session_key = channel_key(shared, provider, channel, preferred)
        .await
        .ok_or("ticketless run session unavailable")?;
    let role = turn_role(
        Some(pool),
        ChannelId::new(channel),
        None,
        Some(&session_key),
    )
    .await;
    let entry = PersistSessionTranscript {
        turn_id: &turn_id,
        session_key: Some(&session_key),
        channel_id: Some(&channel.to_string()),
        agent_id: role.agent_id.as_deref(),
        provider: Some(provider.as_str()),
        user_message: &input,
        assistant_message: if friction.cleaned_response.is_empty() && !friction.reports.is_empty() {
            "NO_REPLY"
        } else {
            &friction.cleaned_response
        },
        events: &payload.events,
        duration_ms: claude_transcript_line_timestamp(&opener)
            .map(|opened| (closed_at - opened).num_milliseconds()),
        turn_started_at_millis: None,
    };
    let Some(mut tx) = begin_ticketless_run_pg(pool, entry, &uuid, closed_at, payload.usage)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(());
    };
    store_api_friction_reports(
        &mut tx,
        &ApiFrictionRecordContext {
            channel_id: channel,
            session_key: Some(&session_key),
            provider: provider.as_str(),
            turn_id: &turn_id,
        },
        &friction,
    )
    .await?;
    tx.commit().await.map_err(|error| error.to_string())
}

async fn record_selector(
    shared: &Arc<SharedData>,
    turn: &ExecutionContext,
    session: &str,
    started: chrono::DateTime<chrono::Utc>,
) -> bool {
    let rotated = turn
        .tmux_session_name
        .as_deref()
        .filter(|_| shared.provider == ProviderKind::Claude)
        .and_then(crate::services::tui_prompt_dedupe::claude_session_rotation_for_tmux)
        .filter(|rotation| rotation.left_session_ids.iter().any(|left| left == session))
        .map(|rotation| rotation.new_session_id);
    let session = rotated.as_deref().unwrap_or(session);
    let channel = ChannelId::new(turn.channel_id);
    if shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .is_some_and(|live| live.cleared)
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
    if let Some(live) = data.sessions.get_mut(&channel).filter(|live| !live.cleared) {
        live.restore_provider_session(Some(session.to_string()));
    }
    true
}

pub(in crate::services::chat::finish) struct NativeEnd<'a> {
    pub session: &'a str,
    pub outcome: TerminalOutcome,
    pub retired_host: bool,
}

#[derive(Default, serde::Serialize)]
pub(in crate::services::chat::finish) struct CompletionPayload {
    body: String,
    events: Vec<SessionTranscriptEvent>,
    #[serde(skip)]
    local_command_parent: Option<String>,
    #[serde(skip)]
    codex_started: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip)]
    closed_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip)]
    source_digest: Option<String>,
    #[serde(skip)]
    record_ids: Vec<String>,
    #[serde(skip)]
    pub(in crate::services::chat::finish) usage: TurnTokenUsage,
}

impl CompletionPayload {
    pub(in crate::services::chat::finish) fn capture(evidence: &Evidence) -> Result<Self, String> {
        let source = evidence
            .ticket
            .source
            .as_ref()
            .ok_or("missing native completion source")?;
        let run = evidence.run.as_ref().map(|run| run.start);
        let mut payload = Self::capture_range(source, run, evidence.range, false)?;
        payload.record_ids.extend(evidence.membership_row.clone());
        Ok(payload)
    }

    fn capture_range(
        source: &Source,
        run: Option<u64>,
        (start, end): (u64, u64),
        ticketless: bool,
    ) -> Result<Self, String> {
        let file = std::fs::File::open(&source.transcript).map_err(|error| error.to_string())?;
        let stamp = capture_stamp(source, &file)?;
        if stamp.len < end {
            return Err("native completion range is not in the source".into());
        }
        let payload = read_run(source, run, (start, end), &file, ticketless)?;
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

    pub(in crate::services::chat::finish) fn capture_digest(
        evidence: &Evidence,
    ) -> Option<(String, Option<String>)> {
        Self::capture(evidence).and_then(|payload| Ok((payload.digest()?, payload.source_digest)))
            .map_err(|error| tracing::warn!(channel_id = evidence.ticket.channel_id, %error, "native completion transcript unavailable"))
            .ok()
    }

    pub(in crate::services::chat::finish) async fn replay(
        evidence: Evidence,
        digest: Option<String>,
        source_digest: Option<String>,
    ) -> Self {
        let Some(digest) = digest else {
            return Self::default();
        };
        let channel = evidence.ticket.channel_id;
        match tokio::task::spawn_blocking(move || {
            let mut transcript = Self::capture(&evidence)?;
            if transcript.digest()? != digest {
                return Err("native completion transcript changed".into());
            }
            if source_digest.is_some() && transcript.source_digest != source_digest {
                transcript.source_digest = None;
                transcript.codex_started = None;
                transcript.closed_at = None;
                transcript.usage = TurnTokenUsage::default();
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

    pub(in crate::services::chat::finish) async fn persist_exact(
        &self,
        shared: &Arc<SharedData>,
        turn: &ExecutionContext,
        (owner, attempt): (&ChannelOwner, &AttemptId),
        expected: Option<&crate::db::session_transcripts::NativeTranscriptRevision>,
        end: NativeEnd<'_>,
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
        let started = self
            .codex_started
            .unwrap_or_else(|| MessageId::new(turn.user_msg_id).created_at());
        let friction = extract_turn_reports(&self.body, &self.events);
        let body = if friction.reports.is_empty() {
            &self.body
        } else {
            &friction.cleaned_response
        };
        if !end.retired_host && !body.trim().is_empty() && (routine || !foreign) {
            let expected = expected.ok_or("native transcript revision not captured")?;
            let agent = match &turn.agent_id {
                Some(agent) => Some(agent.clone()),
                None => {
                    turn_role(
                        shared.pg_pool.as_ref(),
                        channel,
                        turn.channel_name.as_deref(),
                        turn.session_key.as_deref(),
                    )
                    .instrument(crate::logging::pg_census::path(
                        "native_completion.transcript",
                    ))
                    .await
                    .agent_id
                }
            };
            let entry = PersistSessionTranscript {
                turn_id: &turn_id,
                session_key: turn.session_key.as_deref(),
                channel_id: Some(&channel_text),
                agent_id: agent.as_deref(),
                provider: Some(turn.provider.as_str()),
                user_message: &turn.user_text,
                assistant_message: body,
                events: &self.events,
                duration_ms: self
                    .closed_at
                    .and_then(|at| completed_duration_ms(&turn.started_at, at))
                    .map(|ms| ms.min(i32::MAX.into())),
                turn_started_at_millis: Some(started.timestamp_millis()),
            };
            if persist_native_completion_cas_db(
                shared.pg_pool.as_ref(),
                entry,
                &self.record_ids,
                true,
                expected,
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
        if (routine || !foreign) && self.source_digest.is_some() {
            capture_api_friction_reports(
                shared.pg_pool.as_ref(),
                &ApiFrictionRecordContext {
                    channel_id: turn.channel_id,
                    session_key: turn.session_key.as_deref(),
                    provider: turn.provider.as_str(),
                    turn_id: &turn_id,
                },
                &friction,
            )
            .await?;
        }
        if foreign {
            return Ok(());
        }
        let store = owner.lock().await;
        if store.settlement().clear_fence().is_some_and(|clear| {
            clear
                .fence()
                .episode
                .as_ref()
                .is_some_and(|episode| &episode.attempt == attempt)
        }) {
            return Ok(());
        }
        let current = end.retired_host || record_selector(shared, turn, end.session, started).await;
        drop(store);
        if current && self.source_digest.is_some() {
            let current_actor = if !end.retired_host
                && let Some(mailbox) = shared.mailbox_peek(channel)
            {
                mailbox.try_snapshot().await.ok().is_some_and(|current| {
                    current.active_user_message_id == Some(MessageId::new(turn.user_msg_id))
                        && current.active_turn_nonce == turn.turn_nonce
                        && current
                            .cancel_token
                            .is_some_and(|token| token.turn_nonce() == turn.turn_nonce.as_deref())
                })
            } else {
                false
            };
            writer_completion::record_metadata(
                shared,
                turn,
                end.session,
                (end.outcome, self.closed_at),
                self.usage,
                current_actor.then_some(friction.cleaned_response),
                &self.events,
            )
            .await?;
        }
        Ok(())
    }
}

pub(in crate::services::chat::finish) async fn completion_scope(
    shared: &Arc<SharedData>,
    turn: &ExecutionContext,
    turn_id: &str,
) -> (bool, bool) {
    use crate::services::chat::adk_session::build_adk_session_key;
    use crate::services::chat::session_locator::owns_completion_key;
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
