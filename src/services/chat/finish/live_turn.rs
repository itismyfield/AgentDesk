use std::collections::HashMap;
use std::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use serde_json::Value;
use tracing::Instrument;

use super::execution_context::ExecutionContext;
use super::terminal_handler::native_supply::{
    native_completion::{RunFold, completion_scope, turn_role},
    native_terminal::{stamp, still_holds},
    source_binding::channel_attempt,
};
use super::{ChannelId, SharedData};
use crate::db::session_agent_resolution::{SessionAgentEvidence, resolve_session_agent_pg};
use crate::domain::human_input::native_source::Source;
use crate::logging::pg_census::path;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::writer::input_facts::native::Observation;
use crate::services::turn_orchestrator::native_settlement::AttemptId;
use adk_runtime::services::transcript_view::{LiveTranscriptView, TranscriptView};

const NOTICE_INTERVAL: Duration = Duration::from_secs(1);
const NOTIFY: &str = "SELECT adk_notify_dashboard('turn', $1::text, NULL, $2::text, NULL,
        jsonb_build_object('agent_id', $3::text, 'channel_id', $4::text, 'running', $5::bool))
     WHERE NOT EXISTS (SELECT 1 FROM session_transcripts WHERE turn_id = $1::text)";

type SharedSlot = Arc<Mutex<Option<Slot>>>;
type States = HashMap<(usize, u64), State>;

static LIVE: LazyLock<Mutex<States>> = LazyLock::new(Mutex::default);
static NEXT_REVISION: LazyLock<AtomicU64> =
    LazyLock::new(|| AtomicU64::new(chrono::Utc::now().timestamp_micros().unsigned_abs()));

#[derive(Default)]
struct State {
    shared: Weak<SharedData>,
    runs: HashMap<AttemptId, Live>,
    armed: bool,
    changed: bool,
    announced: Vec<Announced>,
}

struct Announced {
    turn_id: String,
    agent_id: Option<String>,
    revision: u64,
}

#[derive(Clone)]
struct Live {
    run: Run,
    slot: SharedSlot,
}

#[derive(Clone, PartialEq)]
struct Run {
    source: Source,
    opener: u64,
    start: u64,
    end: u64,
}

struct Slot {
    seen: Fingerprint,
    run: Run,
    fold: RunFold,
    revision: u64,
    marks: Vec<(u64, usize)>,
}

pub struct RunningTurn {
    turn: ExecutionContext,
    turn_id: String,
    agent_id: Option<String>,
    live: Option<Live>,
}

impl RunningTurn {
    pub fn message(&self) -> Option<crate::domain::ids::MessageId> {
        let id = self.turn.user_msg_id;
        (id != 0).then(|| crate::domain::ids::MessageId::new(id))
    }

    pub fn requester(&self) -> Option<crate::domain::ids::UserId> {
        let id = self.turn.request_owner_user_id;
        (id != 0).then(|| crate::domain::ids::UserId::new(id))
    }
}

impl SharedData {
    pub async fn restarted_turn(
        self: &Arc<Self>,
        channel: u64,
        mailbox: &crate::services::turn_orchestrator::ChannelMailboxSnapshot,
    ) -> Option<RunningTurn> {
        if mailbox.cancel_token.is_some() || mailbox.active_user_message_id.is_some() {
            return None;
        }
        running(self, channel).await.pop()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key(shared: &Arc<SharedData>, channel: u64) -> (usize, u64) {
    (Arc::as_ptr(shared) as usize, channel)
}

fn state<'a>(live: &'a mut States, shared: &Arc<SharedData>, channel: u64) -> &'a mut State {
    live.retain(|_, state| state.shared.strong_count() > 0);
    live.entry(key(shared, channel)).or_insert_with(|| State {
        shared: Arc::downgrade(shared),
        ..State::default()
    })
}

pub(super) fn observed(shared: &Arc<SharedData>, channel: u64, observed: &Observation) {
    let open = (observed.running.iter()).map(|r| (&r.namespace, &r.ticket, r.run, r.range));
    let closed = (observed.evidence.iter())
        .filter_map(|e| Some((&e.namespace, &e.ticket, e.run.as_ref()?.start, e.range)));
    let mut grew = false;
    {
        let mut live = lock(&LIVE);
        let state = state(&mut live, shared, channel);
        for (namespace, ticket, opener, (start, end)) in open.chain(closed) {
            let (Ok(attempt), Some(source)) =
                (channel_attempt(namespace, ticket), ticket.source.clone())
            else {
                continue;
            };
            let run = Run {
                source,
                opener,
                start: start.max(opener),
                end,
            };
            match state.runs.get_mut(&attempt) {
                Some(live) if live.run == run => {}
                Some(live) => {
                    live.run = run;
                    grew = true;
                }
                None => {
                    let slot = SharedSlot::default();
                    state.runs.insert(attempt, Live { run, slot });
                    grew = true;
                }
            }
        }
    }
    if grew {
        changed(shared, channel);
    }
}

async fn agent(shared: &SharedData, turn: &ExecutionContext) -> Option<String> {
    let channel = ChannelId::new(turn.channel_id);
    let name = turn.channel_name.as_deref();
    let role = turn_role(
        shared.pg_pool.as_ref(),
        channel,
        name,
        turn.session_key.as_deref(),
    )
    .instrument(path("live_turn.agent"))
    .await
    .agent_id;
    let Some(pool) = &shared.pg_pool else {
        return role;
    };
    let evidence = SessionAgentEvidence {
        explicit_agent_id: role.as_deref(),
        session_key: turn.session_key.as_deref(),
        ..Default::default()
    };
    resolve_session_agent_pg(pool, evidence)
        .instrument(path("live_turn.agent"))
        .await
}

pub async fn holds_input(shared: &SharedData, channel: u64, message: u64) -> Result<bool, String> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(false);
    };
    let owner = owners.existing(channel).await;
    let Some(owner) = owner.map_err(|error| error.to_string())? else {
        return Ok(false);
    };
    let store = owner.lock().await;
    Ok(store.settlement().attempts().any(|(_, attempt)| {
        attempt.phase.holds_turn()
            && (attempt.attribution.as_ref())
                .is_some_and(|input| input.originals().any(|id| id == message))
    }))
}

pub async fn running(shared: &Arc<SharedData>, channel: u64) -> Vec<RunningTurn> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Vec::new();
    };
    let owner = match owners.existing(channel).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return Vec::new(),
        Err(error) => {
            tracing::warn!(channel_id = channel, %error, "stored running turns unreadable");
            return Vec::new();
        }
    };
    let mut held: Vec<_> = {
        let store = owner.lock().await;
        let settlement = store.settlement();
        let mut live = lock(&LIVE);
        let state = state(&mut live, shared, channel);
        state.runs.retain(|id, _| {
            (settlement.attempt(id)).is_some_and(|attempt| attempt.phase.holds_turn())
        });
        settlement
            .attempts()
            .filter(|(_, attempt)| attempt.phase.holds_turn())
            .filter_map(|(id, attempt)| {
                let attribution = attempt.attribution.as_ref()?;
                let episode = attribution.owning_episode.as_ref()?;
                let mut turn =
                    ExecutionContext::of_episode(&shared.provider, channel, episode).ok()?;
                turn.source_message_ids = attribution.originals().collect();
                Some((turn, state.runs.get(id).cloned()))
            })
            .collect()
    };
    held.sort_by_key(|(turn, _)| turn.user_msg_id);
    let mut turns = Vec::new();
    for (turn, live) in held {
        let turn_id = crate::db::turns::discord_turn_id(channel, turn.user_msg_id);
        let (foreign, routine) = completion_scope(shared, &turn, &turn_id)
            .instrument(path("live_turn.scope"))
            .await;
        if foreign && !routine {
            continue;
        }
        turns.push(RunningTurn {
            agent_id: agent(shared, &turn).await,
            turn,
            turn_id,
            live,
        });
    }
    turns
}

impl Run {
    fn continues(&self, slot: &Slot) -> bool {
        (&self.source, self.opener, self.start)
            == (&slot.run.source, slot.run.opener, slot.run.start)
    }

    fn read<T>(
        &self,
        slot: &Mutex<Option<Slot>>,
        view: impl FnOnce(&Slot) -> T,
    ) -> Result<T, String> {
        let mut held = lock(slot);
        let file = File::open(&self.source.transcript).map_err(|error| error.to_string())?;
        let seen = stamp(&self.source, &file)?;
        let current = match held.take().filter(|slot| self.continues(slot)) {
            Some(slot) if slot.seen == seen && slot.run.end >= self.end => slot,
            kept => self.refreshed(kept, seen, &file)?,
        };
        Ok(view(held.insert(current)))
    }

    fn refreshed(
        &self,
        kept: Option<Slot>,
        seen: Fingerprint,
        file: &File,
    ) -> Result<Slot, String> {
        let kept = match kept {
            Some(slot) => (slot.fold)
                .holds((slot.run.start, slot.run.end), file)
                .map_err(|error| error.to_string())?
                .then_some(slot),
            None => None,
        };
        let mut slot = match kept {
            Some(slot) => slot,
            None => {
                let range = (self.start, self.end);
                let revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
                Slot {
                    seen: seen.clone(),
                    run: Run {
                        end: self.start,
                        ..self.clone()
                    },
                    fold: RunFold::open(&self.source, Some(self.opener), range, file)?.live(),
                    revision,
                    marks: vec![(revision, 0)],
                }
            }
        };
        let size = slot.fold.size();
        let end = slot.run.end.max(self.end);
        slot.fold.read((slot.run.end, end), file)?;
        if !still_holds(&self.source, file, &seen)? {
            return Err("running turn source changed".into());
        }
        if slot.fold.size() != size {
            slot.revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
            slot.marks.push((slot.revision, slot.fold.size().0));
        }
        slot.run.end = end;
        slot.seen = seen;
        Ok(slot)
    }
}

impl Slot {
    fn reading(&self, after: Option<u64>) -> Result<(Value, String, u64, Option<usize>), String> {
        let known = after.and_then(|after| {
            let index = self.marks.binary_search_by_key(&after, |mark| mark.0);
            index.ok().map(|index| self.marks[index].1)
        });
        let events = serde_json::to_value(self.fold.events()).map_err(|error| error.to_string())?;
        Ok((events, self.fold.answer(), self.revision, known))
    }
}

impl RunningTurn {
    fn started_at(&self) -> Option<String> {
        const FORMAT: &str = "%Y-%m-%d %H:%M:%S";
        let local = chrono::NaiveDateTime::parse_from_str(&self.turn.started_at, FORMAT).ok()?;
        let started = local.and_local_timezone(chrono::Local).earliest()?;
        Some(started.to_utc().format(FORMAT).to_string())
    }

    fn revision(&self) -> Option<u64> {
        let live = self.live.as_ref()?;
        live.run.read(&live.slot, |slot| slot.revision).ok()
    }

    fn view(&self, after: Option<u64>) -> Result<LiveTranscriptView, String> {
        let (events, answer, revision, known) = match &self.live {
            Some(live) => (live.run).read(&live.slot, |slot| slot.reading(after))??,
            None => (Value::Array(Vec::new()), String::new(), 0, None),
        };
        let turn = TranscriptView {
            turn_id: self.turn_id.clone(),
            session_key: self.turn.session_key.clone(),
            channel_id: Some(self.turn.channel_id.to_string()),
            agent_id: self.agent_id.clone(),
            provider: Some(self.turn.provider.as_str().to_owned()),
            user_message: self.turn.user_text.clone(),
            assistant_message: answer,
            events,
            created_at: self.started_at().unwrap_or_default(),
            ..TranscriptView::default()
        };
        Ok(LiveTranscriptView::new(turn, revision, known))
    }
}

pub async fn read(
    shared: &Arc<SharedData>,
    channel: u64,
    after: Option<u64>,
) -> Result<Vec<LiveTranscriptView>, String> {
    let turns = running(shared, channel).await;
    if turns.is_empty() {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(move || turns.iter().map(|turn| turn.view(after)).collect())
        .await
        .map_err(|error| error.to_string())?
}

pub fn changed(shared: &Arc<SharedData>, channel: u64) {
    {
        let mut live = lock(&LIVE);
        let state = state(&mut live, shared, channel);
        state.changed = true;
        if std::mem::replace(&mut state.armed, true) {
            return;
        }
    }
    let shared = Arc::downgrade(shared);
    tokio::spawn(async move {
        while let Some(shared) = shared.upgrade() {
            if !due(&shared, channel) {
                return;
            }
            announce(&shared, channel).await;
            drop(shared);
            tokio::time::sleep(NOTICE_INTERVAL).await;
        }
    });
}

fn due(shared: &Arc<SharedData>, channel: u64) -> bool {
    let mut live = lock(&LIVE);
    let state = state(&mut live, shared, channel);
    state.armed = std::mem::take(&mut state.changed);
    let due = state.armed;
    if !due && state.runs.is_empty() && state.announced.is_empty() {
        live.remove(&key(shared, channel));
    }
    due
}

async fn announce(shared: &Arc<SharedData>, channel: u64) {
    let turns = running(shared, channel).await;
    let read = move || {
        use crate::db::session_transcripts::SessionTranscriptEventKind::User;
        use crate::services::agents::delegation::delegations_of;
        let preview = |s: &Slot| {
            (
                s.fold.progress_text(),
                s.fold.events().iter().any(|e| e.kind == User),
            )
        };
        let read = turns.into_iter().map(|turn| {
            let active = delegations_of(&turn.turn.input_origin_ids).next().is_some();
            let answer = turn
                .live
                .as_ref()
                .filter(|_| active)
                .and_then(|live| live.run.read(&live.slot, preview).ok());
            (turn.revision(), turn, answer)
        });
        read.collect::<Vec<_>>()
    };
    let Ok(turns) = tokio::task::spawn_blocking(read).await else {
        return;
    };
    let mut before = std::mem::take(&mut state(&mut lock(&LIVE), shared, channel).announced);
    let mut notices = Vec::new();
    let mut announced = Vec::new();
    for (revision, turn, answer) in turns {
        let known = (before.iter().position(|b| b.turn_id == turn.turn_id))
            .map(|index| before.swap_remove(index).revision);
        let revision = revision.or(known).unwrap_or(0);
        if known != Some(revision) {
            if let (Some(pool), Some((answer, typed))) = (shared.pg_pool.as_ref(), answer) {
                let ctx = &turn.turn;
                crate::services::agents::delegation::observe_request_stage(
                    pool,
                    &ctx.input_origin_ids,
                    ctx.thread_id.unwrap_or(ctx.channel_id),
                    crate::services::agents::delegation::RequestStage::Read,
                )
                .await;
                crate::services::agents::delegation::progress(
                    pool,
                    &ctx.input_origin_ids,
                    ctx.thread_id.unwrap_or(ctx.channel_id),
                    &answer,
                    typed || ctx.source_message_ids.len() > 1,
                    None,
                )
                .await;
            }
            let op = known.map_or("created", |_| "updated");
            notices.push((op, turn.turn_id.clone(), turn.agent_id.clone()));
        }
        announced.push(Announced {
            turn_id: turn.turn_id,
            agent_id: turn.agent_id,
            revision,
        });
    }
    notices.extend((before.into_iter()).map(|turn| ("deleted", turn.turn_id, turn.agent_id)));
    state(&mut lock(&LIVE), shared, channel).announced = announced;
    let Some(pool) = shared.pg_pool.as_ref() else {
        return;
    };
    for (op, turn_id, agent_id) in notices {
        let sent = sqlx::query(NOTIFY)
            .bind(turn_id)
            .bind(op)
            .bind(agent_id)
            .bind(channel.to_string())
            .bind(op != "deleted")
            .execute(pool)
            .instrument(path("live_turn.notice"))
            .await;
        if let Err(error) = sent {
            tracing::warn!(channel_id = channel, %error, "running turn change not announced");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::terminal_handler::native_supply::native_terminal::read_probe;
    use super::*;
    use crate::domain::provider::ProviderKind;
    use serde_json::json;
    use std::io::Write;

    const ROWS_WRITTEN_AT_FIRST: usize = 2;

    struct Transcript {
        _dir: tempfile::TempDir,
        turn: RunningTurn,
        later: String,
    }

    fn rows(rows: &[Value]) -> String {
        rows.iter().map(|row| format!("{row}\n")).collect()
    }

    fn claude() -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let assistant = |id: &str, block: Value| {
            json!({"type":"assistant","uuid":id,"sessionId":"native","timestamp":"2026-12-25T01:00:05Z",
            "message":{"id":id,"role":"assistant","content":[block]}})
        };
        let before = vec![assistant(
            "previous",
            json!({"type":"text","text":"previous turn"}),
        )];
        let input = vec![
            json!({"type":"user","uuid":"own","sessionId":"native","timestamp":"2026-12-25T01:00:00Z",
        "message":{"role":"user","content":"question"}}),
        ];
        let work = vec![
            assistant("one", json!({"type":"text","text":"first part"})),
            assistant(
                "two",
                json!({"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}),
            ),
            json!({"type":"user","uuid":"three","sessionId":"native","timestamp":"2026-12-25T01:00:07Z",
            "message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_1","content":"listing"}]}}),
            assistant("four", json!({"type":"text","text":"second part 한글"})),
        ];
        (before, input, work)
    }

    fn codex() -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let event = |payload: Value| json!({"type":"event_msg","timestamp":"2026-12-25T01:00:00Z","payload":payload});
        let item = |payload: Value| json!({"type":"response_item","timestamp":"2026-12-25T01:00:05Z","payload":payload});
        let message = |role: &str, kind: &str, text: &str| {
            item(json!({"type":"message","role":role,"content":[{"type":kind,"text":text}]}))
        };
        let before = vec![
            event(json!({"type":"task_started","turn_id":"previous"})),
            message("assistant", "output_text", "previous turn"),
            event(
                json!({"type":"task_complete","turn_id":"previous","last_agent_message":"previous turn"}),
            ),
        ];
        let input = vec![
            event(json!({"type":"task_started","turn_id":"ours"})),
            json!({"type":"turn_context","payload":{"turn_id":"ours","model":"gpt-native"}}),
            message("user", "input_text", "question"),
        ];
        let work = vec![
            message("assistant", "output_text", "first part"),
            item(
                json!({"type":"function_call","name":"shell","call_id":"call_1","arguments":"{\"command\":[\"ls\"]}"}),
            ),
            item(json!({"type":"function_call_output","call_id":"call_1","output":"listing"})),
            message("assistant", "output_text", "second part 한글"),
        ];
        (before, input, work)
    }

    fn transcript(provider: &str) -> Transcript {
        let (before, input, mut work) = if provider == "codex" {
            codex()
        } else {
            claude()
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("native.jsonl");
        let head = rows(&before);
        let opened = head.clone() + &rows(&input);
        let later = work.split_off(ROWS_WRITTEN_AT_FIRST);
        let written = opened.clone() + &rows(&work);
        std::fs::write(&path, &written).unwrap();
        let meta = path.metadata().unwrap();
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&meta);
        let run = Run {
            source: Source {
                origin: Source::origin(Value::Null, provider.into(), "native".into(), path),
                file: [dev, ino],
                offset: 0,
                binding_watermark: None,
            },
            opener: head.len() as u64,
            start: opened.len() as u64,
            end: written.len() as u64,
        };
        let provider = ProviderKind::from_str(provider).unwrap();
        let live = Live {
            run,
            slot: SharedSlot::default(),
        };
        let turn = RunningTurn {
            turn: ExecutionContext::new(provider, 42, 7, 43, "question".into()),
            turn_id: "discord:42:43".into(),
            agent_id: None,
            live: Some(live),
        };
        Transcript {
            _dir: dir,
            turn,
            later: rows(&later),
        }
    }

    impl Transcript {
        fn live(&mut self) -> &mut Live {
            self.turn.live.as_mut().unwrap()
        }

        fn append(&mut self, bytes: &[u8]) {
            let path = &self.live().run.source.transcript;
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(bytes).unwrap();
        }

        fn capture_all(&mut self) {
            let run = &mut self.live().run;
            run.end = run.source.transcript.metadata().unwrap().len();
        }

        fn replace(&mut self, from: &str, to: &str) {
            let path = &self.live().run.source.transcript;
            let text = std::fs::read_to_string(path).unwrap();
            std::fs::write(path, text.replace(from, to)).unwrap();
            let file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            let later = std::time::SystemTime::now() + Duration::from_secs(1);
            file.set_modified(later).unwrap();
        }

        fn read(&self, after: Option<u64>) -> LiveTranscriptView {
            self.turn.view(after).unwrap()
        }
    }

    fn events(live: &LiveTranscriptView) -> Vec<Value> {
        live.turn.events.as_array().unwrap().clone()
    }

    #[test]
    fn a_running_turn_reads_like_its_finished_record_and_resumes_after_a_known_revision() {
        for provider in ["claude", "codex"] {
            let mut transcript = transcript(provider);
            let first = transcript.read(None);
            assert_eq!(
                (first.status, first.partial, first.turn.turn_id.as_str()),
                ("running", false, "discord:42:43")
            );
            assert_eq!(first.turn.user_message, "question");
            assert_eq!(first.turn.assistant_message, "first part", "{provider}");
            let kinds = |live| -> Vec<_> {
                let kind = |event: Value| event["kind"].as_str().unwrap().to_owned();
                events(live).into_iter().map(kind).collect()
            };
            assert_eq!(kinds(&first), ["assistant", "tool_use"], "{provider}");

            let later = transcript.later.clone();
            let split = later.find('한').unwrap() + 1;
            transcript.append(&later.as_bytes()[..split]);
            let torn = transcript.read(Some(first.revision));
            assert!(torn.partial && events(&torn).is_empty(), "{provider}");
            assert_eq!(torn.revision, first.revision, "{provider}");
            transcript.append(&later.as_bytes()[split..]);
            transcript.capture_all();
            let rest = transcript.read(Some(first.revision));
            let whole = transcript.read(None);
            assert!(rest.partial && !whole.partial && rest.revision > first.revision);
            let last = events(&rest).pop().unwrap();
            assert_eq!(last["kind"], "assistant", "{provider}");
            assert_eq!(last["content"], "second part 한글", "{provider}");
            let joined = [events(&first), events(&rest)].concat();
            assert_eq!(joined, events(&whole), "{provider}");
            assert_eq!(rest.turn.assistant_message, whole.turn.assistant_message);
            assert!(!json!(whole).to_string().contains("previous turn"));
            for unknown in [0, whole.revision + 1] {
                let full = transcript.read(Some(unknown));
                assert!(!full.partial, "{provider}: {unknown}");
                assert_eq!(events(&full), events(&whole));
            }
        }
    }

    #[test]
    fn tool_result_alone_advances_the_live_card_to_its_recorded_status() {
        for provider in ["claude", "codex"] {
            for failed in [false, true] {
                let mut run = transcript(provider);
                let first = run.read(None);
                let mut row: Value =
                    serde_json::from_str(run.later.lines().next().unwrap()).unwrap();
                if provider == "claude" {
                    row["message"]["content"][0]["is_error"] = failed.into();
                } else {
                    row["payload"]["is_error"] = failed.into();
                }
                run.append(rows(&[row]).as_bytes());
                run.capture_all();
                let delta = run.read(Some(first.revision));
                assert!(
                    delta.partial && delta.revision > first.revision,
                    "{provider}"
                );
                let outcome = events(&delta);
                assert_eq!(outcome.len(), 1);
                let result = &outcome[0];
                assert_eq!(result["kind"], "tool_result");
                assert!(result["content"].is_null());
                assert_eq!(result["span_id"], events(&first)[1]["span_id"]);
                assert_eq!(result["is_error"], failed);
                assert_eq!(result["status"], if failed { "error" } else { "success" });
                assert_eq!(
                    [events(&first), outcome.clone()].concat(),
                    events(&run.read(None))
                );
                assert!(events(&run.read(Some(delta.revision))).is_empty());
                let source = &run.live().run;
                let range = (source.start, source.end);
                let file = File::open(&source.source.transcript).unwrap();
                let mut recorded =
                    RunFold::open(&source.source, Some(source.opener), range, &file).unwrap();
                recorded.read(range, &file).unwrap();
                let call = json!(recorded.events());
                for key in ["span_id", "tool_name", "status", "is_error"] {
                    assert_eq!(result[key], call[1][key], "{provider} {key}");
                }
            }
        }
    }

    #[test]
    fn a_hundred_viewers_read_each_transcript_change_once() {
        let mut transcript = transcript("claude");
        transcript.append(b"{");
        let first = transcript.read(None);
        let _again = read_probe::after_next_read(|_| Err(std::io::Error::other("read again")));
        for _ in 1..100 {
            assert_eq!(transcript.read(None).revision, first.revision);
        }
    }

    #[test]
    fn a_rewritten_transcript_never_continues_what_a_viewer_holds() {
        for grown in [false, true] {
            let mut transcript = transcript("claude");
            let before = transcript.read(None);
            transcript.replace("first part", "other part");
            if grown {
                let later = transcript.later.clone();
                transcript.append(later.as_bytes());
                transcript.capture_all();
            }
            let now = transcript.read(Some(before.revision));
            assert!(!now.partial && now.revision > before.revision);
            assert!(now.turn.assistant_message.starts_with("other part"));
        }
    }

    #[test]
    fn a_replaced_transcript_is_refused_instead_of_mixed() {
        let mut transcript = transcript("claude");
        transcript.read(None);
        let path = transcript.live().run.source.transcript.clone();
        let next = path.with_extension("next");
        std::fs::write(&next, std::fs::read(&path).unwrap()).unwrap();
        std::fs::rename(&next, &path).unwrap();
        assert!(transcript.turn.view(None).is_err());
    }
}
