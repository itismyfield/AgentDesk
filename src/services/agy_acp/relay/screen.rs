use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;
use serde::{Deserialize, Serialize};

use crate::services::agy_acp::session_files::log_path;
use crate::services::session_host::model::{
    BlockedKind, HostMutation, HostStatusObservation, InterruptOutcome, Osc7501State, agy_question,
};

use crate::services::turn_summary_line::Outcome;

pub trait ScreenHost: Send + Sync {
    fn status(&self) -> HostStatusObservation;
    fn submit(&self, text: &str) -> HostMutation;
    fn start(&self, text: &str, _: u64) -> bool {
        !matches!(self.submit(text), HostMutation::Refused(_))
    }
    fn merge(&self);
    fn interrupt(&self) -> InterruptOutcome;
    fn close(&self) -> Result<(), String>;
}

#[derive(Clone)]
pub struct Screen(Arc<dyn ScreenHost>);

impl Screen {
    pub fn is_interruption(text: &str) -> bool {
        matches!(text, ENDED | STALLED | CUT)
    }

    pub fn is_notice(text: &str) -> bool {
        matches!(text, UNREAD | "화면 agy의 상태를 읽지 못하고 있어요.")
            || crate::services::session_host::model::is_agy_question(text)
    }

    pub(crate) fn steer(&self, text: &str, tool: Option<&(PathBuf, u64)>) -> bool {
        let working = || matches!(self.0.status(), HostStatusObservation::Reported(now) if now.state == Osc7501State::Working);
        if is_command(text) || text.trim().is_empty() || !working() {
            return false;
        }
        match self.0.submit(text) {
            HostMutation::Refused(_) => false,
            HostMutation::Indeterminate(_) => true,
            HostMutation::Confirmed => {
                if let Some((path, end)) = tool
                    && working()
                    && path.metadata().is_ok_and(|file| file.len() == *end)
                {
                    self.0.merge();
                }
                true
            }
        }
    }

    async fn run<T: Send + 'static>(
        &self,
        act: impl FnOnce(&dyn ScreenHost) -> T + Send + 'static,
    ) -> Result<T, String> {
        let host = self.0.clone();
        tokio::task::spawn_blocking(move || act(&*host))
            .await
            .map_err(|error| error.to_string())
    }

    async fn status(&self) -> Result<HostStatusObservation, String> {
        self.run(|host| host.status()).await
    }

    pub fn new(host: Arc<dyn ScreenHost>) -> Self {
        Self(host)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn refresh_host_observation_for_tests(&self) {
        self.status().await.unwrap();
    }

    async fn close(&self) -> Result<bool, String> {
        let closed = self.run(|host| host.close()).await?;
        if let Err(why) = &closed {
            tracing::warn!(%why, "agy screen did not close");
        }
        Ok(closed.is_ok())
    }
}

const ENDED: &str =
    "작업 창이 닫혀 답을 끝까지 받지 못했어요. 같은 대화를 이어가려면 다시 보내 주세요.";
const UNREAD: &str = "작업 창의 상태를 읽지 못했어요. 창이 열려 있는지 확인해 주세요.";
const STALLED: &str = "답이 끝나기 전에 멈췄어요. 작업 창을 확인해 주세요.";
const CUT: &str = "작업 창에 새 글이 들어와 답을 멈췄어요. 남은 답은 작업 창에서 확인해 주세요.";

#[derive(Default, Deserialize)]
#[serde(default)]
struct Step {
    #[serde(skip)]
    end: u64,
    step_index: u64,
    #[serde(rename = "type")]
    kind: String,
    source: String,
    status: String,
    content: String,
    tool_calls: Vec<serde_json::Value>,
    thinking: Option<String>,
    created_at: serde_json::Value,
    exit_code: Option<i64>,
    model: Option<String>,
}

impl Step {
    fn cancelled(&self) -> bool {
        let status = self.status.as_str();
        matches!(status, "CANCELED" | "CANCELLED" | "ABORTED" | "INTERRUPTED")
    }

    fn running_task_id(&self) -> Option<&str> {
        let timed = self.content.strip_prefix("Created At: ")?;
        let (_, body) = timed.split_once('\n')?;
        let task = body.strip_prefix("Tool is running as a background task with task id: ")?;
        task.lines().next()?.split_whitespace().next()
    }

    fn command_exit(&self) -> Option<(&str, i64)> {
        if self.source != "SYSTEM" || self.status != "DONE" {
            return None;
        }
        let (_, body) = self.content.split_once("<SYSTEM_MESSAGE>\n")?;
        let message = body.strip_prefix("[Message] ")?;
        let (header, text) = message.split_once(" content=Task id \"")?;
        let sender = header
            .split_ascii_whitespace()
            .find_map(|s| s.strip_prefix("sender="))?;
        let result = text.strip_prefix(sender)?.strip_prefix("\" ")?;
        let (notice, _) = result.split_once("\n</SYSTEM_MESSAGE>")?;
        let (_, code) = notice.split_once("Command exited with code ")?;
        let code = code.lines().next()?.strip_suffix('.')?.parse().ok()?;
        Some((sender, code))
    }

    fn timestamp(&self) -> Option<i64> {
        self.created_at.as_i64().or_else(|| {
            let date = chrono::DateTime::parse_from_rfc3339(self.created_at.as_str()?).ok()?;
            Some(date.timestamp())
        })
    }
}

#[derive(Clone)]
struct Log {
    path: PathBuf,
    read: u64,
    partial: bool,
}

impl Log {
    fn of(folder: &Path, conversation: &str) -> Option<Self> {
        let path = log_path(folder, conversation, "transcript_full.jsonl")?;
        Some(Self::at(path, 0))
    }
    fn at(path: PathBuf, read: u64) -> Self {
        Self {
            path,
            read,
            partial: false,
        }
    }

    fn position(&self) -> (PathBuf, u64) {
        (self.path.clone(), self.read)
    }

    fn take(&mut self, end: u64) -> io::Result<Vec<Step>> {
        let mut file = match std::fs::File::open(&self.path) {
            Err(error) if self.read == 0 && error.kind() == io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            file => file?,
        };
        if file.metadata()?.len() < self.read {
            return Err(io::Error::other("agy transcript truncated"));
        }
        file.seek(SeekFrom::Start(self.read))?;
        let mut text = Vec::new();
        file.take(end.saturating_sub(self.read))
            .read_to_end(&mut text)?;
        let whole = text.iter().rposition(|byte| *byte == b'\n');
        let whole = whole.map_or(0, |at| at + 1);
        self.partial = whole < text.len();
        let mut steps = Vec::new();
        for line in text[..whole].split_inclusive(|byte| *byte == b'\n') {
            self.read += line.len() as u64;
            if line.len() > 1 {
                let mut step: Step = serde_json::from_slice(line)?;
                step.end = self.read;
                steps.push(step);
            }
        }
        Ok(steps)
    }
}

async fn read_log(mut log: Log) -> Result<(Log, Vec<Step>), String> {
    let read = tokio::task::spawn_blocking(move || log.take(u64::MAX).map(|steps| (log, steps)));
    read.await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect()
}

fn is_command(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or_default();
    word.starts_with('!')
        || word
            .strip_prefix('/')
            .is_some_and(|name| !name.contains('/'))
}

const START_WAIT: Duration = Duration::from_secs(15);
const REST_WAIT: Duration = Duration::from_secs(30);
const UNSURE_POLLS: u32 = 6;

fn screen_question(observer: &impl RecordedObserver, kind: Option<BlockedKind>) -> String {
    if kind == Some(BlockedKind::Permission)
        && let Some(notice) = observer.screen_permission()
    {
        return notice;
    }
    agy_question(kind)
}

async fn screen_ready(screen: &Screen) -> Result<(bool, Option<i64>), PromptFailure> {
    use HostStatusObservation::{Exited, Reported};
    let until = Instant::now() + START_WAIT;
    loop {
        let refused = match screen.status().await? {
            Reported(now) if now.rests() => return Ok((false, now.reported_at)),
            Reported(now)
                if now.state == Osc7501State::Blocked
                    && now.kind == Some(BlockedKind::Permission) =>
            {
                return Ok((true, now.reported_at));
            }
            Exited => return Err(PromptFailure::Refused(ENDED.into())),
            _ if Instant::now() < until => {
                tokio::time::sleep(POLL).await;
                continue;
            }
            Reported(now) if now.state == Osc7501State::Blocked => agy_question(now.kind),
            Reported(_) => return Err("activity_not_quiet".into()),
            _ => format!("{UNREAD} 글은 보내지 않았어요."),
        };
        return Err(PromptFailure::Refused(refused));
    }
}

async fn wait_for_permission(
    screen: &Screen,
    cancel: Option<&CancelToken>,
    observer: &mut impl RecordedObserver,
    prompt: &mut output::RecordedPrompt,
    epoch: u64,
) -> Result<bool, String> {
    let _pending = permission_wait(prompt.ownership(), epoch);
    let notice = screen_question(observer, Some(BlockedKind::Permission));
    say(&mut prompt.output, &notice, true);
    prompt.output.notice_ends.insert(prompt.output.body.len());
    observer.observed(prompt).await?;
    let mut beat = Instant::now();
    while cancel.and_then(cancel_kind).is_none() {
        tokio::time::sleep(POLL).await;
        match screen.status().await? {
            HostStatusObservation::Reported(now) if now.rests() => return Ok(true),
            HostStatusObservation::Exited => break,
            _ => {}
        }
        heartbeat_if_due(observer, &mut beat).await?;
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ScreenEnd {
    AnsweredAtRest,
    AnsweredBeforeInput,
    AnsweredBeforeWake,
    AnsweredOnExit,
    AnsweredWithPending,
    Cancelled,
    CancelledByRequest,
    StopUnconfirmed,
    TranscriptError,
    Interrupted,
    Cut,
    Stalled,
    Unsent,
    NeverStarted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenDecision {
    reason: ScreenEnd,
    end: u64,
    next: u64,
    pending: Vec<u64>,
    stop_at: Option<u64>,
}

impl ScreenDecision {
    pub fn outcome(&self) -> Outcome {
        use ScreenEnd::*;
        match self.reason {
            AnsweredAtRest | AnsweredBeforeInput | AnsweredBeforeWake | AnsweredOnExit
            | AnsweredWithPending => Outcome::Completed,
            Cancelled | CancelledByRequest => Outcome::Cancelled,
            _ => Outcome::Failed,
        }
    }

    pub fn notice(&self) -> Option<&'static str> {
        match self.reason {
            ScreenEnd::Cut => Some(CUT),
            ScreenEnd::Stalled => Some(STALLED),
            ScreenEnd::Interrupted => Some(ENDED),
            _ => None,
        }
    }

    pub fn pending(&self) -> &[u64] {
        &self.pending
    }

    pub fn cancelled_inputs(&self) -> &[u64] {
        if self.outcome() == Outcome::Cancelled {
            &self.pending
        } else {
            &[]
        }
    }

    fn finish(self, prompt: &mut output::RecordedPrompt, turn: &ScreenTurn) {
        use output::{RecordedTerminal, StopReason};
        match self.reason {
            ScreenEnd::StopUnconfirmed => say(
                &mut prompt.output,
                "중지 요청이 전달됐는지 확인하지 못했어요. 작업 창을 확인해 주세요.",
                false,
            ),
            ScreenEnd::Unsent => say(
                &mut prompt.output,
                "기다리던 글을 작업 창에 전달하지 못했어요. 다시 보내 주세요.",
                false,
            ),
            ScreenEnd::CancelledByRequest => {
                for tool in turn.tools.iter().filter(|t| t.task.is_some()) {
                    if let Some(call) = prompt.output.tools.get_mut(&tool.id) {
                        call.may_still_run = true;
                    }
                }
            }
            _ => {}
        }
        let terminal = match self.outcome() {
            Outcome::Completed => RecordedTerminal::Stop(StopReason::EndTurn),
            Outcome::Cancelled => RecordedTerminal::Stop(StopReason::Cancelled),
            _ => RecordedTerminal::Refused,
        };
        prompt.terminal = Some((self.next, terminal));
        prompt.terminal_at = Some(chrono::Utc::now());
        prompt.screen_decision = Some(self);
    }
}

enum Wait {
    Incomplete,
    Working,
    Stopping,
    Interrupt(bool),
    CloseWindow(ScreenDecision),
}

enum Verdict {
    Ongoing(Wait),
    Ended(ScreenDecision),
}

#[derive(Default)]
struct Observation<'a> {
    resting: bool,
    gone: bool,
    incomplete: bool,
    expired: bool,
    joined: bool,
    request: Option<bool>,
    host: Option<&'a HostStatusObservation>,
    quiet: bool,
    orphan: bool,
}

fn judge_screen_turn(
    turn: &ScreenTurn,
    steered: &BTreeSet<u64>,
    view: Observation<'_>,
    saved: Option<&ScreenDecision>,
) -> Verdict {
    use ScreenEnd::*;
    use Verdict::*;
    if let Some(saved) = saved {
        return Ended(saved.clone());
    }
    let matched = turn.inputs.len() == steered.len();
    let finish = |reason| Ended(turn.decision(reason, steered));
    if view.orphan {
        return if view.resting || view.gone {
            finish(NeverStarted)
        } else {
            Ongoing(Wait::Working)
        };
    }
    if view.incomplete {
        return Ongoing(Wait::Incomplete);
    }
    if turn.stopping.is_none() {
        if let Some(end) = turn.explicit {
            return finish(end);
        }
        if turn.answered && matched {
            if turn.over {
                return finish(if turn.wake {
                    AnsweredBeforeWake
                } else {
                    AnsweredBeforeInput
                });
            }
            if view.gone {
                return finish(AnsweredOnExit);
            }
            if view.resting {
                return finish(AnsweredAtRest);
            }
        }
    }
    if let Some(force) = view
        .request
        .filter(|_| !turn.over || turn.stopping.is_some())
    {
        if view.gone {
            return finish(CancelledByRequest);
        }
        if let Some(stop) = &turn.stopping {
            if stop.outcome == InterruptOutcome::Exited {
                return finish(CancelledByRequest);
            }
            let settled = matches!(view.host, Some(HostStatusObservation::Reported(now))
                if matches!(now.state, Osc7501State::Idle | Osc7501State::Done)
                    && (turn.answered || stop.during_tool || turn.baseline.zip(now.reported_at).is_some_and(|(before, after)| after > before)));
            let refused = matches!(
                stop.outcome,
                InterruptOutcome::Refused(_) | InterruptOutcome::Indeterminate(_)
            );
            let ready = if turn.tools.is_empty() {
                turn.over || view.quiet && (settled || stop.outcome == InterruptOutcome::Stopped)
            } else {
                !refused
                    && !turn.over
                    && view.quiet
                    && settled
                    && turn.tools.iter().all(|t| t.task.is_some() && !t.after_stop)
            };
            if ready {
                return finish(if refused {
                    StopUnconfirmed
                } else {
                    CancelledByRequest
                });
            }
            if turn.over || stop.since.elapsed() < REST_WAIT {
                return Ongoing(Wait::Stopping);
            }
            if view.quiet && turn.tools.is_empty() {
                return finish(StopUnconfirmed);
            }
        }
        return Ongoing(Wait::Interrupt(force));
    }
    if view.joined {
        return Ongoing(Wait::Working);
    }
    if turn.over {
        return finish(Cut);
    }
    if view.gone || view.expired {
        if turn.answered {
            return finish(AnsweredWithPending);
        }
        if !turn.started {
            if turn.after.is_some() {
                return finish(NeverStarted);
            }
            if !view.gone {
                return Ongoing(Wait::CloseWindow(turn.decision(Stalled, steered)));
            }
        }
        return finish(if view.gone { Interrupted } else { Stalled });
    }
    Ongoing(Wait::Working)
}

pub struct ScreenWindow {
    resting: bool,
    exited: bool,
    blocked: bool,
    working: bool,
    saved: HashMap<TurnKey, ScreenDecision>,
}

impl ScreenWindow {
    pub fn external(available: bool) -> Self {
        Self {
            resting: true,
            exited: available,
            blocked: false,
            working: !available,
            saved: HashMap::new(),
        }
    }

    pub fn close_watch(&self) -> bool {
        self.exited
    }
    pub fn track_progress(&self) -> bool {
        self.working
    }
    pub fn needs_attention(&self) -> bool {
        self.blocked
    }
    pub fn restore(&mut self, key: TurnKey, decision: ScreenDecision) {
        self.saved.insert(key, decision);
    }
}

impl Screen {
    pub async fn window(&self) -> ScreenWindow {
        let mut view = ScreenWindow {
            resting: false,
            exited: false,
            blocked: false,
            working: false,
            saved: HashMap::new(),
        };
        match self.status().await {
            Ok(HostStatusObservation::Exited) => view.exited = true,
            Ok(HostStatusObservation::Reported(now)) => {
                view.resting = now.rests();
                view.working = now.state == Osc7501State::Working;
                view.blocked = now.state == Osc7501State::Blocked;
            }
            _ => {}
        }
        view
    }

    pub async fn orphaned(&self) -> bool {
        let window = self.window().await;
        Self::judge_orphan(window.resting, window.exited)
    }

    fn judge_orphan(resting: bool, gone: bool) -> bool {
        let view = Observation {
            resting,
            gone,
            orphan: true,
            ..Default::default()
        };
        matches!(
            judge_screen_turn(&ScreenTurn::default(), &BTreeSet::new(), view, None),
            Verdict::Ended(_)
        )
    }

    pub fn orphaned_host(seen: HostStatusObservation, gone: bool) -> bool {
        Self::judge_orphan(
            matches!(seen, HostStatusObservation::Reported(now) if now.rests()),
            gone,
        )
    }
}
#[derive(Default)]
struct ScreenTurn {
    wanted: String,
    after: Option<i64>,
    started: bool,
    answered: bool,
    over: bool,
    end: u64,
    wake: bool,
    explicit: Option<ScreenEnd>,
    stop_at: Option<u64>,
    last: u64,
    inputs: Vec<(u64, String)>,
    stopping: Option<ScreenStop>,
    baseline: Option<i64>,
    input_ms: Option<i64>,
    tools: Vec<ScreenTool>,
    notices: VecDeque<(usize, usize, String)>,
    shown: Option<String>,
}

struct ScreenTool {
    id: String,
    result: u64,
    task: Option<String>,
    after_stop: bool,
}

fn request(content: &str) -> Option<&str> {
    let (_, body) = content.split_once("<USER_REQUEST>")?;
    Some(body.rsplit_once("</USER_REQUEST>")?.0)
}

impl ScreenTurn {
    fn consume(&self, content: &str, steered: &mut BTreeSet<u64>) -> bool {
        let Some(body) = request(content) else {
            return false;
        };
        let mut rest = body;
        let mut matched = Vec::new();
        for (id, wanted) in self.inputs.iter().filter(|(id, _)| !steered.contains(id)) {
            let Some(tail) = rest
                .strip_prefix('\n')
                .and_then(|s| s.strip_prefix(wanted.as_str()))
            else {
                break;
            };
            matched.push(*id);
            if tail == "\n" {
                steered.extend(matched);
                return true;
            }
            rest = tail;
        }
        self.inputs.iter().any(|(id, wanted)| {
            body.split_whitespace().eq(wanted.split_whitespace()) && steered.insert(*id)
        })
    }

    fn restore_notices(&mut self, answer: &mut output::TurnOutput) {
        while let Some((ordinal, offset, text)) = self.notices.front() {
            let extra = if answer.body.is_empty() { 0 } else { 2 };
            let end = answer.body.len() + extra + text.len();
            let split = unspoken(answer);
            if *ordinal != answer.activity.len() + usize::from(split) || *offset != end {
                break;
            }
            let (_, _, text) = self.notices.pop_front().unwrap();
            self.notice(answer, text);
        }
    }

    fn notice(&mut self, answer: &mut output::TurnOutput, text: String) {
        if unspoken(answer) {
            say(answer, "", true);
        }
        say(answer, &text, true);
        answer.notice_ends.insert(answer.body.len());
        self.shown = Some(text);
    }

    fn decision(&self, reason: ScreenEnd, steered: &BTreeSet<u64>) -> ScreenDecision {
        ScreenDecision {
            reason,
            end: self.end,
            next: self.last.saturating_add(1),
            pending: self
                .inputs
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| !steered.contains(id))
                .collect(),
            stop_at: self.stop_at,
        }
    }

    fn scan(
        &mut self,
        steps: &mut std::iter::Peekable<impl Iterator<Item = Step>>,
        answer: &mut output::TurnOutput,
        steered: &mut BTreeSet<u64>,
        limit: u64,
    ) {
        while let Some(step) = steps.peek() {
            if step.end > limit {
                self.over = true;
                break;
            }
            if self.started && self.stopping.is_none() {
                if self.explicit.is_some() && !(step.kind == "GENERIC" && step.cancelled()) {
                    break;
                }
                if self.answered
                    && step.kind == "SYSTEM_MESSAGE"
                    && steered.len() == self.inputs.len()
                    && self.notices.is_empty()
                {
                    self.wake = true;
                    self.over = true;
                    break;
                }
                let planner = step.kind == "PLANNER_RESPONSE";
                if (planner || step.kind == "GENERIC") && step.cancelled() {
                    self.explicit = Some(ScreenEnd::Cancelled);
                    if planner {
                        say(answer, &step.content, false);
                    }
                } else if step.kind == "ERROR_MESSAGE"
                    || planner && matches!(step.status.as_str(), "ERROR" | "FAILED")
                {
                    self.explicit = Some(ScreenEnd::TranscriptError);
                }
            }
            if self.started && step.kind == "USER_INPUT" && !self.consume(&step.content, steered) {
                self.over = true;
                if self.stopping.is_none() {
                    break;
                }
            }
            self.apply(steps.next().unwrap(), answer, steered);
        }
    }

    fn apply(&mut self, step: Step, answer: &mut output::TurnOutput, steered: &mut BTreeSet<u64>) {
        let result = step.kind == "GENERIC" || step.kind == "SYSTEM_MESSAGE";

        if self.over && !(self.stopping.is_some() && result && !self.tools.is_empty()) {
            return;
        }
        if self.started && step.kind == "SYSTEM_MESSAGE" {
            answer.screen_inputs.push(step.step_index);
        }
        let time = step.timestamp();
        let millis = time.and_then(|seconds| seconds.checked_mul(1000));
        self.end = step.end;
        self.last = step.step_index;
        match step.kind.as_str() {
            "USER_INPUT" if self.started => {
                self.input_ms = millis;
                answer.screen_inputs.push(step.step_index);
                if self.answered && unspoken(answer) {
                    say(answer, "", true);
                }
                self.answered = false;
            }
            "USER_INPUT" => {
                self.started = self
                    .after
                    .is_none_or(|start| time.is_some_and(|at| at >= start))
                    && !self.wanted.is_empty()
                    && squash(&step.content).contains(&self.wanted);
                if self.started {
                    self.input_ms = millis;
                    answer.screen_inputs.push(step.step_index);
                }
            }
            "PLANNER_RESPONSE" if self.started => {
                self.answered = step.status == "DONE" && step.tool_calls.is_empty();
                if step.status != "DONE" {
                    return;
                }
                if let Some(stop) = &mut self.stopping {
                    stop.during_tool |= !step.tool_calls.is_empty();
                    if !stop.during_tool {
                        say(answer, &step.content, false);
                    }
                } else {
                    if let Some(thought) = step.thinking.filter(|s| !s.trim().is_empty()) {
                        answer
                            .activity
                            .push((answer.body.len(), output::Activity::Thought(thought)));
                    }
                    say(answer, &step.content, !self.answered);
                    if self.answered
                        && !step.content.trim().is_empty()
                        && !crate::utils::format::is_no_reply_only(&step.content)
                    {
                        answer.opening_answered = true;
                        answer.answered_inputs.clone_from(steered);
                    }
                }
                for (index, call) in step.tool_calls.iter().enumerate() {
                    let id = format!("{}:{index}", step.step_index);
                    answer.screen_call(id.clone(), call, millis);
                    self.tools.push(ScreenTool {
                        id,
                        result: step.step_index.saturating_add(index as u64 + 1),
                        task: None,
                        after_stop: self.stopping.is_some(),
                    });
                }
                if let Some(id) = step.model.filter(|id| !id.is_empty()) {
                    answer.model = Some(output::SelectedModel {
                        id,
                        name: None,
                        effort: None,
                    });
                }
            }
            "GENERIC" if step.status == "RUNNING" && step.exit_code.is_none() => {
                if step.source == "MODEL"
                    && let Some(task) = step.running_task_id()
                    && !self.tools.iter().any(|t| t.task.as_deref() == Some(task))
                    && let Some(tool) = self.tools.iter_mut().find(|t| t.result == step.step_index)
                    && tool.task.is_none()
                    && answer.tools.get(&tool.id).and_then(|t| t.name.as_deref())
                        == Some("run_command")
                {
                    tool.task = Some(task.to_owned());
                }
            }
            "GENERIC" | "SYSTEM_MESSAGE" => {
                let (task, exit) = if step.kind == "SYSTEM_MESSAGE" {
                    let Some((task, code)) = step.command_exit() else {
                        return;
                    };
                    (Some(task), Some(code))
                } else {
                    (None, step.exit_code)
                };
                let status = match (step.status.as_str(), exit) {
                    _ if step.cancelled() => "cancelled",
                    ("ERROR" | "FAILED" | "REJECTED" | "DENIED", _) => "failed",
                    (_, Some(0)) | ("DONE", None) => "completed",
                    (_, Some(_)) => "failed",
                    _ => return,
                };
                let ready = self.tools.iter().enumerate().filter(|(_, t)| {
                    t.task.as_deref() == task && (task.is_some() || t.result <= step.step_index)
                });
                if let Some((index, _)) = ready.min_by_key(|(_, t)| t.result != step.step_index) {
                    let tool = self.tools.remove(index);
                    answer.screen_result(&tool.id, exit, status, millis);
                }
            }
            _ => {}
        }
        self.restore_notices(answer);
    }
}

fn unspoken(answer: &output::TurnOutput) -> bool {
    let spoken = answer.activity.last().map_or(0, |(offset, _)| *offset);
    spoken < answer.body.len()
}

fn say(turn: &mut output::TurnOutput, text: &str, more: bool) {
    if !text.trim().is_empty() {
        if !turn.body.is_empty() {
            turn.body.push_str("\n\n");
        }
        turn.body.push_str(text.trim());
    }
    if more {
        let spoken = (turn.body.len(), output::Activity::Message);
        turn.activity.push(spoken);
    }
}

pub(super) async fn drive_screen(
    (launch, screen): (&RelayLaunch, &Screen),
    request: RecordedRequest<'_>,
    authority: Authority<'_>,
    observer: &mut impl RecordedObserver,
    handed_off: &mut bool,
    setup_done: oneshot::Sender<()>,
) -> Result<(), PromptFailure> {
    let opening = request.prompt.is_empty();
    let id = request.resume.ok_or("agy screen has no conversation")?;
    let conversation = uuid::Uuid::parse_str(id).map_err(error)?;
    let log = launch.profile.as_deref().and_then(|at| Log::of(at, id));
    let log = log.ok_or_else(|| {
        PromptFailure::Refused("따로 정한 Gemini 폴더에서는 화면 모드를 쓸 수 없어요.".into())
    })?;
    let (waiting, baseline) = screen_ready(screen).await?;
    observer.bind(id).await?;
    observer.ready().await?;
    if opening {
        return Ok(());
    }
    if is_command(request.prompt) {
        let why = "화면 모드에서는 아직 `/`나 `!`로 시작하는 명령을 보낼 수 없어요.";
        return Err(PromptFailure::Refused(why.into()));
    }
    let owner = (request.key, launch.header().execution_nonce);
    let mut prompt = output::RecordedPrompt::begun(owner, (conversation, id.to_owned()), (1, 0));
    let epoch = authority.1;
    let (ready, setup_done) = if waiting {
        *handed_off = true;
        let _ = setup_done.send(());
        let ready =
            wait_for_permission(screen, request.cancel, observer, &mut prompt, epoch).await?;
        (ready, None)
    } else {
        (true, Some(setup_done))
    };
    let (log, known) = read_log(log).await?;
    let told = known
        .iter()
        .rev()
        .find_map(|step| match step.kind.as_str() {
            "CHECKPOINT" => Some(String::new()),
            "USER_INPUT" if step.content.contains("END_SYSTEM") => Some(squash(&step.content)),
            _ => None,
        });
    let system = request.system.unwrap_or_default();
    let heard = told.is_some_and(|told| told.contains(&format!("{}END_SYSTEM", squash(system))));
    let text = match heard || system.is_empty() {
        true => request.prompt.to_owned(),
        false => crate::services::agy_acp::compose_envelope(system, request.prompt),
    };
    let turn = ScreenTurn {
        wanted: squash(&text),
        baseline,
        ..ScreenTurn::default()
    };
    let cancelled = request.cancel.and_then(cancel_kind).is_some();
    if cancelled && !waiting {
        return Err("agy recorded turn cancelled before its prompt".into());
    }
    *handed_off = true;
    if !ready || cancelled || !screen.run(move |host| host.start(&text, epoch)).await? {
        if !waiting {
            return Err(output::UNSENT.into());
        }
        observer.on_handed_off();
        turn.decision(ScreenEnd::Unsent, &prompt.steered)
            .finish(&mut prompt, &turn);
        prompt.display(epoch);
        observer.observed(&prompt).await?;
        return Ok(());
    }
    let mut header = launch.header().clone();
    header.owner_node = Some(launch.plan().owner.owner_node.clone());
    let seat = SteeringSeat::on_screen(
        screen,
        &header,
        request.key,
        authority,
        observer.steering_cancel(),
    );
    seat.screen_inputs().ready = true;
    observer.on_handed_off();
    if let Some(done) = setup_done {
        let _ = done.send(());
    }
    if let Some(token) = request.cancel {
        token.record_admitted_prompt(id, request.system, known.is_empty(), None);
    }
    screen
        .follow((turn, log, prompt), &seat, request.cancel, epoch, observer)
        .await?;
    Ok(())
}

struct ScreenStop {
    since: Instant,
    outcome: InterruptOutcome,
    during_tool: bool,
}

impl ScreenTurn {
    async fn interrupt(&mut self, screen: &Screen, force: bool) -> Result<(), String> {
        self.stop_at.get_or_insert(self.end);
        let outcome = if self.after.is_none() && (force || self.stopping.is_some()) {
            if screen.close().await? {
                InterruptOutcome::Exited
            } else {
                InterruptOutcome::StillWorking
            }
        } else {
            screen.run(|host| host.interrupt()).await?
        };
        self.stopping = Some(ScreenStop {
            since: Instant::now(),
            outcome,
            during_tool: !self.tools.is_empty()
                || self.stopping.as_ref().is_some_and(|stop| stop.during_tool),
        });
        Ok(())
    }
}

impl Screen {
    pub fn transcript(folder: &Path, id: &str) -> Option<std::path::PathBuf> {
        Some(Log::of(folder, id)?.path)
    }

    pub fn missed(path: &Path, edges: &[u64], sent: &HashSet<u64>) -> std::io::Result<bool> {
        for pair in edges.chunks(2) {
            let mut log = Log::at(path.into(), pair[0]);
            let steps = log.take(pair.get(1).copied().unwrap_or(u64::MAX))?;
            let mut inputs = steps.iter().filter(|s| s.kind == "USER_INPUT");
            if inputs.any(|s| !sent.contains(&s.step_index)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn typed(
        at: (PathBuf, u64),
        source: (std::num::NonZeroU64, uuid::Uuid, uuid::Uuid),
        sent: &HashSet<u64>,
        (resting, expired, exited): (bool, bool, bool),
        limit: impl Future<Output = Result<u64, String>>,
    ) -> Result<(u64, Vec<output::RecordedPrompt>), String> {
        let view = ScreenWindow {
            resting,
            ..ScreenWindow::external(exited)
        };
        Self::read_window(at, source, sent, (&view, expired), limit).await
    }

    pub async fn read_window(
        (path, read): (std::path::PathBuf, u64),
        (channel, execution, conversation): (std::num::NonZeroU64, uuid::Uuid, uuid::Uuid),
        sent: &HashSet<u64>,
        (window, expired): (&ScreenWindow, bool),
        limit: impl Future<Output = Result<u64, String>>,
    ) -> Result<(u64, Vec<output::RecordedPrompt>), String> {
        use crate::services::session_notice::input_notice::input_notice_line;
        use output::RecordedPrompt;
        let (log, steps) = read_log(Log::at(path, read)).await?;
        let limit = limit.await?;
        let mut prompts = Vec::new();
        let mut steps = steps.into_iter().peekable();
        while let Some(step) = steps.next_if(|s| s.end <= limit) {
            if sent.contains(&step.step_index) {
                continue;
            }
            let system = step.kind == "SYSTEM_MESSAGE" && step.source == "SYSTEM";
            let body = request(&step.content).map(str::trim).unwrap_or_default();
            if system && !window.exited && steps.peek().is_none() {
                return Ok((read, prompts));
            }
            let followup = system && steps.peek().is_some_and(|s| s.kind == "PLANNER_RESPONSE");
            if !followup && (step.kind != "USER_INPUT" || body.is_empty()) {
                continue;
            }
            let session = (conversation, conversation.to_string());
            let key = TurnKey::autonomous(channel, execution, step.step_index);
            let mut prompt = RecordedPrompt::begun((key, execution), session, (1, 0));
            prompt.accepted_ms = step.timestamp().and_then(|s| s.checked_mul(1000));
            prompt.followup = followup;
            if !followup {
                say(&mut prompt.output, &input_notice_line(body), true);
            }
            prompt.output.screen_inputs.push(step.step_index);
            let mut turn = ScreenTurn {
                started: true,
                last: step.step_index,
                end: step.end,
                ..Default::default()
            };
            let saved = window.saved.get(&key);
            turn.scan(
                &mut steps,
                &mut prompt.output,
                &mut prompt.steered,
                saved.map_or(limit, |s| s.end),
            );
            let view = Observation {
                resting: window.resting,
                gone: window.exited,
                expired: expired && window.resting,
                incomplete: log.partial && !window.exited && !turn.over,
                ..Default::default()
            };
            if let Verdict::Ended(decision) = judge_screen_turn(&turn, &prompt.steered, view, saved)
            {
                if turn.end != decision.end {
                    return Err("agy saved window boundary unavailable".into());
                }
                decision.finish(&mut prompt, &turn);
            }
            prompts.push(prompt);
        }
        Ok((log.read, prompts))
    }

    pub async fn recover(
        &self,
        (header, key): (&Header, TurnKey),
        (folder, id, user, start): (&Path, &str, &str, i64),
        inputs: Vec<(u64, String)>,
        notices: Vec<(usize, usize, String)>,
        (authority, cancel): (Authority<'_>, Option<&Arc<CancelToken>>),
        observer: &mut impl RecordedObserver,
    ) -> Result<Option<output::RecordedPrompt>, String> {
        let updates = recovery_watch(authority)?;
        if key.destination.get() != header.destination {
            return Err("agy screen recovery destination changed".into());
        }
        let log = Log::of(folder, id).ok_or("invalid agy screen conversation")?;
        let conversation = uuid::Uuid::parse_str(id).map_err(error)?;
        let owner = (key, header.execution_nonce);
        let mut turn = ScreenTurn {
            wanted: squash(user),
            after: Some(start),
            inputs,
            notices: notices.into(),
            ..ScreenTurn::default()
        };
        let session = (conversation, id.to_owned());
        let mut prompt = output::RecordedPrompt::begun(owner, session, (1, 0));
        if let Some(saved) = observer.screen_decision().cloned() {
            let end = saved.end;
            let mut log = log;
            let steps = tokio::task::spawn_blocking(move || log.take(end))
                .await
                .map_err(error)?
                .map_err(error)?;
            turn.restore_notices(&mut prompt.output);
            let mut steps = steps.into_iter().peekable();
            if let Some(at) = saved.stop_at {
                turn.scan(&mut steps, &mut prompt.output, &mut prompt.steered, at);
                turn.over = false;
                turn.stopping = Some(ScreenStop {
                    since: Instant::now(),
                    outcome: InterruptOutcome::Stopped,
                    during_tool: !turn.tools.is_empty(),
                });
            }
            turn.scan(&mut steps, &mut prompt.output, &mut prompt.steered, end);
            if turn.end != end || !turn.notices.is_empty() {
                return Err("agy saved turn boundary unavailable".into());
            }
            let Verdict::Ended(decision) =
                judge_screen_turn(&turn, &prompt.steered, Observation::default(), Some(&saved))
            else {
                unreachable!()
            };
            decision.finish(&mut prompt, &turn);
            observer.observed(&prompt).await?;
            return Ok(Some(prompt));
        }
        begin_display((Path::new(""), header, key), authority, Dialect::Agy, None);
        let _typing = TypingOwner::new(owner, authority.1, observer.typing_bot());
        let stop = recovery_cancel(cancel, key);
        let seat = SteeringSeat::on_screen(self, header, key, authority, Some(stop.clone()));
        let input = (turn, log, prompt);
        let run = self.follow(input, &seat, Some(&stop), authority.1, observer);
        while_owned(updates, run).await
    }

    async fn follow(
        &self,
        (mut turn, mut log, mut prompt): (ScreenTurn, Log, output::RecordedPrompt),
        seat: &SteeringSeat,
        cancel: Option<&CancelToken>,
        epoch: u64,
        observer: &mut impl RecordedObserver,
    ) -> Result<Option<output::RecordedPrompt>, String> {
        let owner = prompt.ownership();
        let resumed = turn.after.is_some();
        let mut resting_before = false;
        let initial = turn.baseline;
        let mut rested = None::<Instant>;
        let mut unsure = 0u32;
        let mut beat = Instant::now();
        let (mut caught_up, mut moved) = (!resumed, false);
        loop {
            let mut open = seat.closing().await;
            let seen = self.status().await?;
            if let HostStatusObservation::Reported(now) = &seen
                && (!now.rests() || turn.baseline.is_none() && turn.stopping.is_none())
            {
                turn.baseline = turn.baseline.max(now.reported_at);
            }
            let accepted = std::mem::take(&mut seat.screen_inputs().accepted);
            let joined = !accepted.is_empty();
            turn.inputs.extend(accepted);
            let read = read_log(log.clone()).await;
            let readable = read.is_ok();
            let mut changed = false;
            if let Ok((next, steps)) = read {
                log = next;
                changed = !steps.is_empty();
                moved |= caught_up && changed;
                caught_up = true;
                turn.restore_notices(&mut prompt.output);
                turn.scan(
                    &mut steps.into_iter().peekable(),
                    &mut prompt.output,
                    &mut prompt.steered,
                    u64::MAX,
                );
            }
            let request = cancel
                .and_then(cancel_kind)
                .or(turn.stopping.is_some().then_some(false));
            {
                let mut inputs = seat.screen_inputs();
                inputs.ready =
                    readable && request.is_none() && !turn.over && (!resumed || turn.started);
                inputs.tool = (!turn.answered && !turn.tools.is_empty() && !log.partial)
                    .then(|| log.position());
            }
            let gone = seen == HostStatusObservation::Exited;
            let (resting, why) = match &seen {
                _ if !readable => (false, Some(UNREAD.to_owned())),
                HostStatusObservation::Reported(now) => match now.state {
                    Osc7501State::Working => (false, None),
                    Osc7501State::Blocked => (false, Some(screen_question(observer, now.kind))),
                    _ => (true, None),
                },
                _ => (gone, (!gone).then(|| UNREAD.to_owned())),
            };
            rested = rested
                .filter(|_| resting && !changed && !joined)
                .or_else(|| resting.then(Instant::now));
            let rests_for = |wait| rested.is_some_and(|since| since.elapsed() >= wait);
            unsure = why.as_ref().map_or(0, |_| unsure.saturating_add(1));
            update_display(owner, epoch, |shown| {
                shown.permission_pending = unsure > 0;
                shown.progress.observe(
                    (!gone && readable && unsure == 0 && !resting && request.is_none())
                        .then_some(&prompt),
                    Some(log.read),
                );
            });
            let view = Observation {
                resting,
                gone,
                joined,
                request,
                incomplete: !readable || log.partial && !gone && !turn.over,
                expired: rests_for(REST_WAIT),
                quiet: rests_for(POLL * 2),
                host: Some(&seen),
                orphan: false,
            };
            let verdict = judge_screen_turn(&turn, &prompt.steered, view, None);
            match verdict {
                Verdict::Ended(ScreenDecision {
                    reason: ScreenEnd::NeverStarted,
                    ..
                }) => {
                    *open = false;
                    return Ok(None);
                }
                Verdict::Ended(end) => {
                    *open = false;
                    end.finish(&mut prompt, &turn);
                }
                Verdict::Ongoing(Wait::Interrupt(force)) => turn.interrupt(self, force).await?,
                Verdict::Ongoing(Wait::CloseWindow(end)) => {
                    if self.close().await? {
                        *open = false;
                        end.finish(&mut prompt, &turn);
                    }
                }
                Verdict::Ongoing(_) => {}
            }
            drop(open);
            if why.is_none() {
                turn.shown = None;
            }
            if let Some(why) = why.filter(|text| {
                (!resumed || turn.started)
                    && unsure >= UNSURE_POLLS
                    && turn.shown.as_ref() != Some(text)
            }) {
                turn.notice(&mut prompt.output, why);
                changed = true;
            }
            let ended = prompt.terminal.is_some();
            let entered = resting
                && !resting_before
                && matches!(&seen,
                HostStatusObservation::Reported(s) if s.reported_at.is_none_or(|at|
                    initial.is_none_or(|old| at > old) && turn.input_ms.is_none_or(|start| at >= start)));
            update_display(owner, epoch, |shown| {
                if turn.started
                    && !turn.answered
                    && let Some(input) = prompt.output.screen_inputs.last()
                {
                    shown.typing.begin(*input);
                }
                if ended || turn.answered || turn.over || gone || entered {
                    shown.typing.close();
                }
            });
            if readable && matches!(seen, HostStatusObservation::Reported(_)) {
                resting_before = resting;
            }
            if !turn.notices.is_empty() && ended {
                return Err("agy screen notices differ from the recorded turn".into());
            }
            if turn.notices.is_empty() && (ended || changed && (!resumed || turn.started)) {
                observer.observed(&prompt).await?;
            }
            prompt.display(epoch);
            if ended {
                return Ok(Some(prompt));
            }
            if heartbeat_if_due(observer, &mut beat).await? && std::mem::take(&mut moved) {
                observer.moved().await;
            }
            while_observing(observer, tokio::time::sleep(POLL)).await?;
        }
    }
}
