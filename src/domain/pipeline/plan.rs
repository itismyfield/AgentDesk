use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::board::{Board, Case, Slot};
use super::definition::{
    BUDGET_STAGE, Candidate, LimitChoice, RETRY_OR_STOP, Stage, Work, option, stop,
};
use crate::domain::provider::ProviderKind;

use super::run::{
    Ask, Executor, Failure, Input, ItemStatus, Kind, NODE_STRAINED, Outcome, Returned, Run, State,
};

const RETRY_MINUTES: [i64; 3] = [1, 5, 15];
const REPOST_MINUTES: i64 = 60;
const RECENT_ROUNDS: usize = 3;
const RETURN_NOTICE_MIN: usize = 2;

enum Release {
    Clock,
    Event,
    Existing,
    Action,
}

macro_rules! waits {
    ($($id:ident, $name:literal, $release:ident, $label:literal;)*) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, serde::Deserialize)]
        pub enum WaitReason { $(#[serde(rename = $name)] $id,)* }
        impl WaitReason {
            pub fn label(self) -> &'static str {
                match self { $(Self::$id => $label,)* }
            }
            pub fn action(self) -> Option<&'static str> {
                let release = match self { $(Self::$id => Release::$release,)* };
                match release {
                    Release::Action => Some(self.label()),
                    Release::Clock | Release::Event | Release::Existing => None,
                }
            }
        }
        pub(crate) static WAIT_LABELS: std::sync::LazyLock<Value> =
            std::sync::LazyLock::new(|| json!({$($name: $label,)*}));
    }
}

waits! {
    Seat, "seat", Event, "시작할 자리가 나기를 기다려요";
    Resource, "resource", Event, "자원을 쓰는 다른 일감이 끝나기를 기다려요";
    AgentRunsFull, "agent_runs_full", Event, "시작할 자리가 나기를 기다려요";
    NodeStrained, "node_strained", Event, "컴퓨터의 메모리에 여유가 나기를 기다려요";
    ProviderLogin, "provider_login", Clock, "다시 로그인해야 해요.\n이 단계를 실행할 컴퓨터에서 AI 계정에 로그인해 주세요.";
    ProviderLimited, "provider_limited", Clock, "AI 사용 한도가 풀리기를 기다려요";
    ProviderPaused, "provider_paused", Action, "AI 서비스가 멈춰 있어요. 서비스의 일시 정지 설정을 확인해 주세요";
    JudgeNotEvaluated, "judge_not_evaluated", Action, "판정자의 평가 기록이 부족해요. 현재 모델의 평가 표본을 확인하고 부족한 표본을 등록해 주세요";
    OnlyMakersLeft, "only_makers_left", Action, "작업자와 다른 판정자를 추가해 주세요";
    NotAsked, "not_asked", Existing, "평가 대상으로 지정한 에이전트를 기다려요";
    NoCandidate, "no_candidate", Action, "맡을 에이전트가 없어요. 이 단계의 후보와 역할 설정을 확인해 주세요";
    FileConflict, "file_conflict", Event, "같은 파일을 고치는 일감이 끝나기를 기다려요";
    RepeatReason, "repeat_reason", Action, "배포한 고침이 같은 완료 기준을 못 채웠어요. 앞 고침이 왜 못 막았는지 일감 input의 repeat_reason에 적어 주세요";
    RepeatDesign, "repeat_design", Action, "같은 완료 기준을 두 번 고쳐 배포했어요. 설계 단계를 다시 하고 다른 AI의 검토를 받아야 구현해요";
    Judging, "judging", Event, "다른 판정이 끝나기를 기다려요";
    RetryAfter, "retry_after", Clock, "오류가 나서 잠시 뒤 다시 해요";
    Needs, "needs", Existing, "앞선 일감을 기다려요";
    Budget, "budget", Existing, "예산이 정해지기를 기다려요";
    HoldCondition, "hold_condition", Existing, "보류 조건이 풀리기를 기다려요";
    HoldImpossible, "hold_impossible", Action, "보류 조건을 충족할 수 없어요. 조건을 바꾸거나 보류를 풀어 주세요";
    WorkspaceMissing, "workspace_missing", Action, "작업 공간 설정이 없어요. 프로젝트의 작업 공간을 다시 연결해 주세요";
    PausedBuildNodes, "paused_build_nodes", Action, "빌드 컴퓨터를 멈춰 두었어요. 일시 정지 설정을 확인해 주세요";
    NoNode, "no_node", Action, "실행을 확인할 수 없어요. 작업 컴퓨터의 연결과 허용 목록, 자원과 봇 채널 연결을 확인해 주세요";
    RepoUnmapped, "repo_unmapped", Action, "저장소를 열 수 없어요. 저장소 연결과 경로를 확인해 주세요";
    WorkDisk, "work_disk", Event, "외장 디스크를 기다려요";
    Stuck, "stuck", Action, "이어서 할 일을 찾지 못했어요. 남은 단계의 시작 조건을 확인해 주세요";
    Unposted, "unposted", Action, "결정 요청이 세 번 이상 실패했어요. 담당자와 채널 연결을 확인하고 결정을 제출해 주세요";
}
use WaitReason as W;

impl WaitReason {
    fn prefer(self, other: Self) -> Self {
        std::cmp::min_by_key(self, other, |w| {
            (w.action().is_some() || *w == W::NotAsked, *w)
        })
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PickRequest {
    pub revision: Uuid,
    pub epoch: i64,
    pub stage: String,
    pub key: String,
    pub digest: String,
    pub attempt: i32,
    pub role: &'static str,
    pub difficulty: &'static str,
    pub writer: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Picked {
    pub provider: ProviderKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub reason: Option<String>,
}

pub type PickOrder<'a> = dyn Fn(PickRequest) -> Result<Option<Picked>, WaitReason> + Sync + 'a;

pub struct Desk<'a> {
    pub only: Option<(&'a str, &'a str)>,
    pub seat: bool,
    pub(crate) tools_allowed: bool,
    pub files_available: bool,
    pub repeat: Option<W>,
    pub released: bool,
    pub load: &'a dyn Fn(&Stage, &str, &Candidate) -> Result<usize, W>,
    pub pick: Option<&'a PickOrder<'a>>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Plan {
    pub reserved: Vec<Uuid>,
    pub cancel: Vec<Uuid>,
    pub waiting: Vec<Waiting>,
    pub status: ItemStatus,
    pub released: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Waiting {
    pub stage: String,
    pub key: String,
    pub reason: W,
    pub until: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemStage"))]
pub struct StageView {
    pub id: String,
    pub key: String,
    pub state: Value,
    pub started: bool,
    pub attempt: usize,
    pub duration_ms: Option<i64>,
    pub retry_reasons: Vec<String>,
    pub run_id: Option<Uuid>,
    pub thread: Option<Value>,
}

#[derive(Default)]
pub(super) struct Step {
    pub kind: Kind,
    pub ask: Option<Ask>,
    pub target: Option<Uuid>,
    pub digest: Option<String>,
    pub people: bool,
}

type Place<'a> = (&'a str, &'a str);
type Assignment = (String, Option<String>);

impl Plan {
    pub(crate) fn wait(&mut self, (stage, key): Place, reason: W, until: Option<DateTime<Utc>>) {
        self.waiting.push(Waiting {
            stage: stage.to_owned(),
            key: key.to_owned(),
            reason,
            until,
        });
    }
}

impl Case {
    pub fn plan(&mut self, desk: &Desk) -> Plan {
        self.adopt_merge();
        let mut board = self.apply();
        let stopped = |run: &Run| run.ended(Outcome::Stopped) && run.revoked_at.is_none();
        let failed = self.runs.iter().any(stopped);
        while !failed && self.take_best(&board) {
            board = self.apply();
        }
        let mut plan = Plan::default();
        for index in 0..self.runs.len() {
            let run = &self.runs[index];
            if !run.open() || !(failed || self.stale(&board, run)) {
                continue;
            }
            if run.state == State::Reserved || run.executor == Executor::Decision {
                self.close(index, Outcome::Superseded);
            } else {
                plan.cancel.push(run.id);
            }
        }
        let mut passed_over = false;
        if !failed {
            let reserved;
            (reserved, passed_over) = self.starts(&board, desk, &mut plan);
            plan.reserved = reserved.iter().map(|run| run.id).collect();
            self.runs.extend(reserved);
        }
        self.sum_up(&board, failed, passed_over, &mut plan);
        plan
    }

    fn take_best(&mut self, board: &Board) -> bool {
        let mut best = Vec::new();
        let stages = self.definition.stages.iter();
        for stage in stages.filter(|stage| stage.takes_best()) {
            for (key, slot) in board.slots(&stage.id).into_iter().flatten() {
                let open = |run: &Run| run.at(&stage.id, key) && run.open();
                if self.runs.iter().any(open) || self.judging(stage, key) {
                    continue;
                }
                let found = match slot.appeal {
                    Some(_) => {
                        let made = self.chosen(board, stage, key);
                        made.map(|(made, draft)| (made.id, draft.name.clone()))
                    }
                    None => self.best_round(stage, key, slot),
                };
                let judges = self.definition.judges_of(stage);
                let missed = judges.filter_map(|judge| board.slot(&judge.id, key)?.failing);
                let missed = missed.flat_map(|judge| self.runs[judge].failures.iter().flatten());
                let missed: Vec<_> = missed.cloned().collect();
                best.extend(found.map(|(id, draft)| (id, draft, missed)));
            }
        }
        for run in &mut self.runs {
            if let Some((id, draft, missed)) = best.iter().find(|(id, ..)| *id == run.id) {
                run.accept(*id, draft.clone());
                run.failures
                    .get_or_insert_default()
                    .extend_from_slice(missed);
            }
        }
        !best.is_empty()
    }

    fn best_round(&self, stage: &Stage, key: &str, slot: &Slot) -> Option<(Uuid, String)> {
        if slot.made.is_some() || slot.input.is_none() {
            return None;
        }
        let current = |run: &&Run| run.at(&stage.id, key) && run.fits(&slot.digest);
        let history: Vec<_> = self.runs.iter().filter(current).collect();
        self.over_limit(stage, key, &history)?;
        let reset = self.reset(&stage.id, key);
        let decided = |id: Uuid| {
            let mut runs = self.runs.iter();
            runs.any(|by| by.id == id && by.executor == Executor::Decision)
        };
        let refused = |failure: &Failure| failure.from.is_none_or(decided);
        let sent_back = |run: &Run| {
            let twins = self.runs.iter().filter(|old| old.beside(run));
            let mut twins = twins.filter(|old| old.products().eq(run.products()));
            twins.any(|old| old.failures.iter().flatten().any(refused))
        };
        let rejected = history.iter().filter(|run| {
            let judged = run.attempt > reset && run.ended(Outcome::Rejected);
            judged && !sent_back(run)
        });
        let scored = rejected.filter_map(|run| {
            let (name, score) = self.best_draft(run)?;
            Some((score, run.id, name))
        });
        let (_, id, name) = scored.max_by_key(|(score, ..)| *score)?;
        Some((id, name.to_owned()))
    }

    fn judging(&self, stage: &Stage, key: &str) -> bool {
        let mut judges = self.definition.judges_of(stage);
        judges.any(|judge| {
            let mut runs = self.runs.iter();
            runs.any(|run| run.at(&judge.id, key) && run.open())
        })
    }

    pub fn taken_as_best(&self, input: &Input) -> Vec<(&Stage, Vec<&Run>)> {
        let seen = self.ancestors(input);
        let stages = self.definition.stages.iter().map(|stage| {
            let runs = seen.iter().map(|index| &self.runs[*index]);
            let runs = runs.filter(|run| run.stage_id == stage.id && run.taken_as_best());
            let mut runs: Vec<_> = runs.collect();
            runs.sort_by(|left, right| left.instance_key.cmp(&right.instance_key));
            (stage, runs)
        });
        stages.filter(|(_, runs)| !runs.is_empty()).collect()
    }

    pub fn place(&self, run: &Run) -> String {
        let place = format!("{} {}회차", run.instance_key, self.round(run));
        place.trim_start().to_owned()
    }

    pub(super) fn stale(&self, board: &Board, run: &Run) -> bool {
        if run.evidence["hold_review"].is_object() {
            return false;
        }
        if run.stage_id == BUDGET_STAGE {
            return self.budget(board).is_none();
        }
        let target = |by: &Run| by.open() && run.target_run_id == Some(by.id);
        if self.runs.iter().any(target) {
            return false;
        }
        let acted = |by: &Run| {
            let watched = by.target_run_id == Some(run.id) && by.ended(Outcome::Granted);
            watched && !by.chose("wait")
        };
        let stage = self.definition.stage(&run.stage_id);
        let stage = stage.filter(|stage| !self.skipped(stage));
        let Some(stage) = stage.filter(|_| !self.runs.iter().any(acted)) else {
            return true;
        };
        let Some(slots) = board.slots(&stage.id) else {
            return false;
        };
        let targets = run.input.ask.as_ref().and_then(|ask| ask.targets.as_ref());
        slots.get(&run.instance_key).is_none_or(|slot| {
            let moved = slot.input.is_some() && !run.fits(&slot.digest);
            let spare = slot.made.is_some() && slot.appeal.is_none();
            moved || slot.exempt || spare || targets.is_some() && targets != slot.appeal.as_ref()
        })
    }

    fn starts(&self, board: &Board, desk: &Desk, plan: &mut Plan) -> (Vec<Run>, bool) {
        let mut asked = self.runs.iter().rev();
        let held = asked
            .find(|run| run.evidence["waiting_condition"] == true)
            .filter(|run| run.open() || self.asks_again(board, run));
        let question = self.budget(board);
        let mut runs = Vec::new();
        let mut passed_over = false;
        for stage in &self.definition.stages {
            for (key, slot) in board.slots(&stage.id).into_iter().flatten() {
                let place = (&*stage.id, &**key);
                if held.is_some_and(|run| !run.at(place.0, place.1)) {
                    continue;
                }
                let Some(step) = self.next(board, stage, key, slot, plan) else {
                    continue;
                };
                if desk.only.is_some_and(|only| only != place) {
                    passed_over = true;
                    continue;
                }
                let paid = step.kind == Kind::Work && self.paid(stage).is_some();
                let run = match question.is_some() && paid {
                    true => Err(W::Budget),
                    false => self.begin(stage, key, slot, step, desk),
                };
                match run {
                    Ok(mut run) => {
                        if held.is_some() {
                            run.evidence["waiting_condition"] = json!(true);
                        }
                        runs.push(run);
                    }
                    Err(reason @ (W::ProviderLimited | W::ProviderLogin | W::RetryAfter)) => {
                        let held = |r: &&Run| r.at(place.0, place.1) && r.provider_wait().is_some();
                        let times = self.runs.iter().filter(held).filter_map(|r| r.check_after);
                        let until = times.filter(|at| *at > self.now).min();
                        plan.wait(place, reason, until);
                    }
                    Err(reason) => plan.wait(place, reason, None),
                }
            }
        }
        let place = (BUDGET_STAGE, "");
        let asked = self.runs.iter().filter(|run| run.at(BUDGET_STAGE, ""));
        let asked: Vec<_> = asked.collect();
        let unfunded = plan.waiting.iter().any(|by| by.reason == W::Budget);
        if held.is_none() && unfunded && !asked.iter().any(|run| run.open()) {
            let step = self.pace(place, &asked, Kind::Ask, question, plan);
            let ask = |step| self.reserve(place, step, "", Input::default(), Executor::Decision);
            runs.extend(step.map(ask));
        }
        (runs, passed_over)
    }

    fn sum_up(&self, board: &Board, failed: bool, passed_over: bool, plan: &mut Plan) {
        let left = self.unfinished(board).filter(|_| !failed);
        let release = self.definition.release_after.as_ref();
        let release = release.and_then(|id| self.definition.stage(id));
        let release = release.filter(|stage| !self.outside_level(stage));
        plan.released = release.map_or(left.is_none() && !failed, |stage| {
            self.complete(board, stage)
        });
        let open = |people: bool| {
            let mut open = self.runs.iter().filter(|run| run.open());
            open.any(|run| (run.executor == Executor::Decision || run.flagged()) == people)
        };
        let mut waiting = plan.waiting.iter();
        let alone = waiting.all(|waiting| matches!(waiting.reason, W::Budget | W::Judging));
        plan.status = match left {
            _ if failed => ItemStatus::Failed,
            None => ItemStatus::Done,
            Some(_) if open(true) && !open(false) && alone => ItemStatus::NeedsDecision,
            Some(_) => ItemStatus::Running,
        };
        let quiet = !open(true) && !open(false) && plan.waiting.is_empty() && !passed_over;
        if let Some(stage) = left.filter(|_| quiet) {
            plan.wait((&stage.id, ""), W::Stuck, None);
        }
        let mut reported = BTreeSet::new();
        for run in self.runs.iter().filter(|run| run.open()) {
            use State::*;
            let evidence = &run.evidence;
            let repo_error = run.agent().is_some()
                && evidence["error"].is_string()
                && evidence["error_at"].is_null();
            let reason = match run.state {
                Unknown => W::NoNode,
                Reserved | Consumed | Started if evidence["node_offline"] == true => W::NoNode,
                Reserved if evidence["paused_build"] == true => W::PausedBuildNodes,
                Reserved | Consumed if repo_error => W::RepoUnmapped,
                Reserved | Consumed if evidence["worktree_dir_missing"].is_string() => W::WorkDisk,
                Reserved if run.waiting_resource().is_some() => W::Resource,
                Reserved if evidence[NODE_STRAINED] == true => W::NodeStrained,
                Consumed | Started if run.session_waits(self.now) => {
                    if evidence[NODE_STRAINED] == true {
                        W::NodeStrained
                    } else {
                        W::Resource
                    }
                }
                Reserved if evidence["idle"] == true => W::NoNode,
                Reserved | Consumed | Started | Settled => continue,
            };
            if reported.insert((&run.stage_id, &run.instance_key, reason)) {
                plan.wait((&run.stage_id, &run.instance_key), reason, None);
            }
        }
        let mut seen = BTreeSet::new();
        for last in self.runs.iter().rev() {
            let place = (&*last.stage_id, &*last.instance_key);
            if !seen.insert(place) || last.executor != Executor::Decision {
                continue;
            }
            let retry = |w: &Waiting| w.reason == W::RetryAfter && last.at(&w.stage, &w.key);
            if !last.open() && !plan.waiting.iter().any(retry) {
                continue;
            }
            let settled = |r: &&Run| r.beside(last) && !r.open();
            let history = self.runs.iter().rev().filter(settled);
            let failed = |r: &&Run| {
                r.executor == Executor::Decision
                    && r.kind == last.kind
                    && r.input_digest == last.input_digest
                    && r.ended(Outcome::Errored)
            };
            if history.take_while(failed).take(3).count() == 3 {
                plan.wait(place, W::Unposted, None);
            }
        }
    }

    fn next(
        &self,
        board: &Board,
        stage: &Stage,
        key: &str,
        slot: &Slot,
        plan: &mut Plan,
    ) -> Option<Step> {
        let place = (&*stage.id, key);
        let open = |id: &str| self.runs.iter().find(|run| run.at(id, key) && run.open());
        let current = |run: &Run| run.at(&stage.id, key) && run.fits(&slot.digest);
        let history: Vec<_> = self.runs.iter().filter(|run| current(run)).collect();
        if let Some(run) = open(&stage.id) {
            let watches = |by: &Run| by.open() && by.target_run_id == Some(run.id);
            let alone = run.flagged() && current(run) && !self.runs.iter().any(watches);
            let watch = alone.then(|| self.pace(place, &history, Kind::Triage, None, plan));
            return watch.flatten();
        }
        let judging = self.judging(stage, key);
        if let Some(targets) = &slot.appeal {
            if judging && stage.takes_best() {
                plan.wait(place, W::Judging, None);
                return None;
            }
            let ask = self.appeal(board, stage, key, targets);
            return self.pace(place, &history, Kind::Limit, Some(ask), plan);
        }
        if !self.vacant(board, stage, key, slot) {
            return None;
        }
        if let Some(asked) = self.unanswered(stage, key, slot) {
            let step = self.pace(place, &history, Kind::Ask, asked.input.ask.clone(), plan);
            let digest = Some(asked.input_digest.clone());
            return step.map(|step| Step { digest, ..step });
        }
        let last = history.iter().rev().find(|run| run.worked());
        if judging && last.is_some_and(|run| run.ended(Outcome::Rejected)) {
            plan.wait(place, W::Judging, None);
            return None;
        }
        if let Some((class, missed)) = self.over_limit(stage, key, &history) {
            let ask = self.limit_ask(stage, class, missed.len(), &history);
            return self.pace(place, &history, Kind::Limit, Some(ask), plan);
        }
        let ask = match &stage.run {
            Work::Decision { decision } => {
                let several = self.definition.by_draft(stage);
                let names = slot.input.iter().flat_map(|input| &input.candidates);
                let options = decision.options(names.filter(|_| several));
                Some(Ask::new(decision.ask.clone(), options))
            }
            _ => None,
        };
        let skip_if = stage.judge().and_then(|judge| judge.skip_if.as_ref());
        let tool = skip_if.and_then(|call| self.tools.get(&call.tool));
        let free = tool.is_some_and(|tool| tool.paid.is_none());
        let asked = history.iter().any(|run| run.ended(Outcome::NotSkipped));
        let kind = [Kind::Work, Kind::Skip][usize::from(free && !asked)];
        self.pace(place, &history, kind, ask, plan)
    }

    fn vacant(&self, board: &Board, stage: &Stage, key: &str, slot: &Slot) -> bool {
        let judged = stage.judges().and_then(|id| board.slot(id, key));
        let judged = judged.filter(|_| slot.failing.is_some());
        let appealed = [Some(slot), judged]
            .into_iter()
            .flatten()
            .any(|by| by.appeal.is_some());
        let open = |run: &Run| run.at(&stage.id, key) && run.open();
        let empty = slot.made.is_none() && slot.input.is_some();
        empty && !appealed && !self.runs.iter().any(open)
    }

    fn unanswered(&self, stage: &Stage, key: &str, slot: &Slot) -> Option<&Run> {
        let asks = |run: &Run| {
            run.kind == Kind::Ask && run.evidence["hold_review"].is_null()
                || run.ended(Outcome::NeedsDecision)
        };
        let mut runs = self.runs.iter().rev().filter(|run| run.at(&stage.id, key));
        let asked = runs.find(|run| run.fits(&slot.digest) && asks(run));
        asked.filter(|run| !run.answered())
    }

    fn asks_again(&self, board: &Board, run: &Run) -> bool {
        let (stage, key) = (self.definition.stage(&run.stage_id), &*run.instance_key);
        let place = stage.zip(board.slot(&run.stage_id, key));
        place.is_some_and(|(stage, slot)| {
            let asked = self.unanswered(stage, key, slot);
            self.vacant(board, stage, key, slot) && asked.is_some_and(|by| by.id == run.id)
        })
    }

    fn retry_at(&self, last: &Run, streak: usize) -> Option<DateTime<Utc>> {
        let delay = RETRY_MINUTES
            .get(streak.checked_sub(1)?)
            .unwrap_or(&REPOST_MINUTES);
        let at = last.settled_at? + Duration::minutes(*delay);
        (at > self.now).then_some(at)
    }

    pub fn review_due(&self, last: &Run) -> bool {
        let same =
            |r: &&Run| r.evidence["hold_review"]["since"] == last.evidence["hold_review"]["since"];
        let attempts = self.runs.iter().rev().filter(same);
        let streak = attempts.take_while(|r| r.ended(Outcome::Errored)).count();
        self.retry_at(last, streak).is_none()
    }

    fn pace(
        &self,
        place: Place,
        history: &[&Run],
        kind: Kind,
        ask: Option<Ask>,
        plan: &mut Plan,
    ) -> Option<Step> {
        let mut watched = history.iter().rev().filter(|run| run.kind != Kind::Triage);
        let target = watched.find(|run| run.open() || run.ended(Outcome::Errored));
        let target = target.map(|run| run.id);
        let errored =
            |run: &Run| run.ended(Outcome::Errored) && [kind, Kind::Triage].contains(&run.kind);
        let moot = |run: &Run| errored(run) && ![None, target].contains(&run.target_run_id);
        let past = history.iter().rev().filter(|run| !run.voided());
        let past = past.filter(|run| !moot(run));
        let errors: Vec<_> = past.take_while(|run| errored(run)).collect();
        let triages = errors.iter().filter(|run| run.kind == Kind::Triage).count();
        let stuck = kind == Kind::Triage || triages > 0 || errors.len() > RETRY_MINUTES.len();
        let target = target.filter(|_| ask.is_none() && stuck);
        let (kind, streak) = match target {
            Some(_) => (Kind::Triage, triages),
            None => (kind, errors.len()),
        };
        if let Some(until) = errors.first().and_then(|run| self.retry_at(run, streak)) {
            plan.wait(place, W::RetryAfter, Some(until));
            return None;
        }
        Some(Step {
            kind,
            ask,
            target,
            digest: None,
            people: streak > RETRY_MINUTES.len(),
        })
    }

    fn begin(
        &self,
        stage: &Stage,
        key: &str,
        slot: &Slot,
        mut step: Step,
        desk: &Desk,
    ) -> Result<Run, W> {
        let skip_if = stage.judge().and_then(|judge| judge.skip_if.as_ref());
        let mut assignment = None;
        let asks = step.ask.is_some() || step.people;
        if let Some(W::RepeatDesign) = desk.repeat
            && step.kind == Kind::Work
            && !asks
            && stage.implements()
        {
            return Err(W::RepeatDesign);
        }
        let executor = match (step.kind, &stage.run, skip_if) {
            _ if asks => Executor::Decision,
            (Kind::Work, _, _)
                if stage.maker().is_some()
                    && !desk.files_available
                    && !(desk.released && self.after_release(slot)) =>
            {
                return Err(W::FileConflict);
            }
            (Kind::Skip, _, Some(call)) => Executor::Tool(call.clone()),
            (Kind::Work, Work::Tool(call), _) => Executor::Tool(call.clone()),
            (Kind::Work, Work::Agent { agent, .. }, _) => {
                let (by, reasons) = self.candidate(stage, key, slot, agent, desk)?;
                assignment = reasons;
                Executor::Agent(by)
            }
            _ => match self.candidate(stage, key, slot, "triage", desk) {
                Ok((by, _)) => Executor::Agent(by),
                Err(W::NoCandidate | W::JudgeNotEvaluated) => Executor::Decision,
                Err(reason) => return Err(reason),
            },
        };
        let allowed = match &executor {
            Executor::Tool(_) => desk.tools_allowed,
            Executor::Agent(_) | Executor::Decision => desk.seat,
        };
        if !allowed && step.ask.is_none() && !step.people {
            return Err(W::Seat);
        }
        if executor == Executor::Decision {
            step.ask.get_or_insert_with(|| triage_ask(stage));
        }
        let input = slot.input.clone().unwrap_or_default();
        let implements = step.kind == Kind::Work && !asks && stage.implements();
        let digest = step.digest.take().unwrap_or_else(|| slot.digest.clone());
        let mut run = self.reserve((&stage.id, key), step, &digest, input, executor);
        if let Some((note, answered)) = assignment {
            run.evidence["assignment_reason"] = json!(note);
            if let Some(reason) = answered {
                run.evidence["pick_reason"] = json!(reason);
            }
        }
        let returned = implements.then(|| self.returned_to(&run)).flatten();
        if let Some(returned) = returned {
            run.evidence["returned"] = json!(returned);
        }
        Ok(run)
    }

    fn after_release(&self, slot: &Slot) -> bool {
        let release = self.definition.release_after.as_deref();
        let seen = slot.input.iter().flat_map(|input| self.ancestors(input));
        let mut stages = seen.map(|index| &*self.runs[index].stage_id);
        stages.any(|id| Some(id) == release)
    }

    fn candidate(
        &self,
        stage: &Stage,
        key: &str,
        slot: &Slot,
        role: &str,
        desk: &Desk,
    ) -> Result<(Candidate, Option<Assignment>), W> {
        let works = stage.role() == Some(role);
        let blamed = stage.blames();
        let seen = slot.input.iter().flat_map(|input| self.ancestors(input));
        let seen = seen.map(|index| &self.runs[index]);
        let seen = seen.filter(|run| works && blamed.contains(&*run.stage_id));
        let handed_over = |made: &Run, old: &Run| {
            old.beside(made) && old.attempt < made.attempt && old.withdrew_at_limit()
        };
        let makers = seen.flat_map(|made| {
            let before = self.runs.iter().filter(move |old| handed_over(made, old));
            before.chain([made])
        });
        let makers: Vec<_> = makers.filter_map(|r| Some((r, r.agent()?))).collect();
        let past = || self.runs.iter().rev().filter(|run| run.at(&stage.id, key));
        let mut rounds = past().filter(|run| works && run.worked());
        let previous = rounds.find(|run| !run.ended(Outcome::Errored));
        let previous = previous.and_then(Run::agent);
        let mut reason = W::NoCandidate;
        let mut ranked = Vec::new();
        let mut unavailable: BTreeMap<&str, W> = BTreeMap::new();
        let pool = self.definition.pool(stage, role, self.level.as_deref());
        let same_candidate = |other: &Candidate, by: &Candidate| {
            other == by
                || (other.subject() == by.subject()
                    && other.level == by.level
                    && other.rework == by.rework
                    && (pool.iter().filter(|c| c.subject() == by.subject()).count() == 1
                        || (by.model.is_none() && by.effort.is_none())))
        };
        for by in &pool {
            let by = *by;
            let mine =
                || past().filter(|run| run.agent().is_some_and(|other| same_candidate(other, by)));
            let full =
                |run: &&Run| run.ended(Outcome::NotStarted) && run.check_after > Some(self.now);
            let login = |r: &Run| r.provider_wait() == Some(W::ProviderLogin);
            let moves = |r: &Run| login(r) && r.node_id.as_ref().is_some_and(|n| n != "threads");
            let full = mine().find(|run| full(run) && !moves(run));
            let own = makers.iter().any(|(made, maker)| {
                maker.subject() == by.subject()
                    || maker.provider == by.provider
                        && made.builds(&self.definition)
                        && stage.judges() == Some(&made.stage_id)
            });
            if own {
                reason = reason.prefer(W::OnlyMakersLeft);
                unavailable
                    .entry(by.provider.as_str())
                    .and_modify(|before| *before = before.prefer(W::OnlyMakersLeft))
                    .or_insert(W::OnlyMakersLeft);
                continue;
            }
            if previous.is_some() && by.rework == Some(false) {
                continue;
            }
            let failed = |run: &Run| run.ended(Outcome::Errored) && run.input_digest == slot.digest;
            let other = previous.is_some_and(|previous| !same_candidate(previous, by));
            let near = makers.iter().any(|(_, m)| m.provider == by.provider);
            let why = match (desk.load)(stage, role, by) {
                Err(blocked) => blocked,
                Ok(_) if full.is_some() => full
                    .and_then(Run::provider_wait)
                    .unwrap_or(W::AgentRunsFull),
                Ok(load) => {
                    ranked.push(((mine().any(failed), other, near, load), by));
                    continue;
                }
            };
            unavailable
                .entry(by.provider.as_str())
                .and_modify(|before| *before = before.prefer(why))
                .or_insert(why);
            reason = reason.prefer(why);
        }
        if ranked.is_empty() {
            return Err(reason);
        }
        let kind = match role {
            "implementer" | "impl" | "implement" | "writer" => Some("impl"),
            "designer" | "design" => Some("design"),
            "reviewer" | "review" => Some("review"),
            "verifier" | "verify" => Some("verify"),
            "triage" => None,
            _ => match stage.id.as_str() {
                "implement" => Some("impl"),
                "design" => Some("design"),
                "review" | "design_review" => Some("review"),
                "verify" => Some("verify"),
                _ => None,
            },
        };
        let companies: BTreeSet<_> = pool.iter().map(|by| &by.provider).collect();
        let picked = if desk.seat
            && works
            && role != "triage"
            && companies.len() > 1
            && let (Some(pick), Some(kind)) = (desk.pick, kind)
        {
            let writer = matches!(kind, "review" | "verify")
                .then(|| {
                    makers
                        .iter()
                        .rev()
                        .find(|(run, _)| stage.judges() == Some(run.stage_id.as_str()))
                        .or_else(|| makers.last())
                })
                .flatten()
                .map(|(_, by)| by.provider.clone());
            let only = stage
                .level
                .as_ref()
                .filter(|levels| levels.len() == 1)
                .and_then(BTreeSet::first);
            let difficulty = match only.or(self.level.as_ref()).map(String::as_str) {
                Some("top" | "극상") => "극상",
                Some("high" | "상") => "상",
                Some("low" | "small" | "하") => "하",
                _ => "중",
            };
            Some(pick(PickRequest {
                revision: self.revision_id,
                epoch: self.control_epoch,
                stage: stage.id.clone(),
                key: key.to_owned(),
                digest: slot.digest.clone(),
                attempt: self.last(&stage.id, key) + 1,
                role: kind,
                difficulty,
                writer,
            })?)
        } else {
            None
        };
        let preferred = picked.as_ref().and_then(Option::as_ref);
        let preferred = preferred.map(|answer| &answer.provider);
        let first = |by: &Candidate| preferred.is_some_and(|p| p.as_str() != by.provider);
        let eligible = ranked.iter().any(|(_, by)| !first(by));
        let (_, by) = ranked
            .into_iter()
            .min_by_key(|((failed, rework, near, load), by)| {
                (*failed, *rework, *near, first(by), *load)
            })
            .ok_or(reason)?;
        let selected = ProviderKind::from_str_or_unsupported(&by.provider);
        let actual = selected.display_name();
        let note = picked.as_ref().map(|_| match preferred {
            Some(p) if p == &selected => format!("배정 규칙이 {actual}를 골랐어요"),
            Some(p) if companies.iter().any(|name| name.as_str() == p.as_str()) => {
                let why = match (eligible, unavailable.get(p.as_str())) {
                    (true, _) => "기존 재작업·심사 조건을 우선해",
                    (_, Some(W::ProviderLimited)) => "한도가 차서",
                    (_, Some(W::ProviderLogin)) => "로그인이 필요해",
                    (_, Some(W::ProviderPaused)) => "일시 정지되어",
                    (_, Some(W::OnlyMakersLeft)) => "만든 회사라서",
                    (_, Some(W::JudgeNotEvaluated)) => "심사 조건이 맞지 않아",
                    _ => "맡을 수 없어",
                };
                format!(
                    "배정 규칙은 {}였지만 {why} {actual}가 맡았어요",
                    p.display_name()
                )
            }
            Some(p) => format!(
                "배정 규칙의 {}가 후보에 없어 목록 순서대로 {actual}가 맡았어요",
                p.display_name()
            ),
            None => format!("배정 규칙의 답이 없어 담당 목록 순서대로 {actual}가 맡았어요"),
        });
        let mut chosen = by.clone();
        let valid_token = |token: &String| {
            !token.is_empty() && !token.starts_with('-') && !token.contains(char::is_whitespace)
        };
        let answered = picked.flatten().and_then(|answer| {
            if answer.provider == selected && self.definition.takes_model(role) {
                let effort = answer.effort.filter(valid_token);
                if let Some(model) = answer.model.filter(valid_token) {
                    chosen.model = Some(model);
                    chosen.effort = effort;
                } else if let Some(effort) = effort {
                    chosen.effort = Some(effort);
                }
            }
            answer.reason
        });
        Ok((chosen, note.map(|note| (note, answered))))
    }

    pub(super) fn reserve(
        &self,
        (stage, key): Place,
        step: Step,
        digest: &str,
        input: Input,
        executor: Executor,
    ) -> Run {
        let tool = executor.tool().and_then(|name| self.tools.get(name));
        let work = self.definition.stage(stage);
        let work = work.filter(|_| step.kind == Kind::Work);
        Run {
            id: Uuid::new_v4(),
            item_uid: self.item_uid,
            pipeline_revision_id: self.revision_id,
            stage_id: stage.to_owned(),
            instance_key: key.to_owned(),
            attempt: self.last(stage, key) + 1,
            kind: step.kind,
            target_run_id: step.target,
            input_digest: digest.to_owned(),
            estimate_usd: work.and_then(|stage| self.price(stage, input.element.as_ref())),
            input: Input {
                ask: step.ask,
                ..input
            },
            resource: tool.and_then(|tool| tool.resource.clone()).or_else(|| {
                matches!(&executor, Executor::Agent(_))
                    .then(|| work.and_then(|stage| stage.resource.clone()))
                    .flatten()
            }),
            executor,
            control_epoch: self.control_epoch,
            evidence: json!({}),
            reserved_at: self.now,
            ..Run::default()
        }
    }

    fn over_limit<'a>(
        &self,
        stage: &Stage,
        key: &str,
        history: &[&'a Run],
    ) -> Option<(&'a str, BTreeSet<i32>)> {
        let reset = self.reset(&stage.id, key);
        let mut missed: BTreeMap<&str, BTreeSet<i32>> = BTreeMap::new();
        for run in history.iter().filter(|run| run.attempt > reset) {
            let judged = run.failures.iter().flatten();
            for failure in judged.filter(|failure| failure.from.is_some()) {
                let own = stage.on_fail.get(&failure.class) == Some(&stage.id);
                if run.ended(Outcome::Rejected) || own && run.ended(Outcome::Failed) {
                    let rounds = missed.entry(&failure.class).or_default();
                    rounds.insert(run.attempt);
                }
            }
        }
        missed
            .into_iter()
            .find(|(class, by)| by.len() >= stage.limit(class))
    }

    pub fn failed_rounds(&self, run: &Run) -> Option<Vec<Value>> {
        let stage = self.definition.stage(&run.stage_id)?;
        let same = |old: &&Run| old.beside(run) && old.fits(&run.input_digest) && old.worked();
        let history: Vec<_> = self.runs.iter().filter(same).collect();
        let (class, missed) = self.over_limit(stage, &run.instance_key, &history)?;
        let counted = |old: &&Run| missed.contains(&old.attempt);
        let relevant = |f: &&Failure| f.from.is_some() && f.class == class;
        let describe = |old: &Run| {
            let judged = old.failures.iter().flatten().filter(relevant);
            let reasons: Vec<_> = judged.flat_map(|f| &f.reasons).collect();
            json!({"round": self.round(old), "reasons": reasons})
        };
        Some(history.into_iter().filter(counted).map(describe).collect())
    }

    fn limit_ask(&self, stage: &Stage, class: &str, count: usize, history: &[&Run]) -> Ask {
        let name = &stage.name;
        let question =
            format!("{name} 단계가 같은 종류의 문제로 {count}번 떨어졌어요. 어떻게 할까요?");
        let mut ask = Ask::new(question, Vec::new());
        let maker = stage.maker();
        for choice in maker.map_or(&RETRY_OR_STOP[..], |maker| maker.on_limit.choices()) {
            match choice {
                LimitChoice::Retry => {
                    let limit = stage.limit(class);
                    let detail = format!(
                        "이 단계를 다시 실행해요. 같은 종류의 문제로 {limit}번 더 떨어지면 다시 물어요."
                    );
                    ask.options.push(option("retry", "다시 시도", detail));
                }
                LimitChoice::Stop => ask.options.push(stop()),
                LimitChoice::Accept => {
                    let rounds = history.iter().rev();
                    let rejected = rounds.filter(|run| run.ended(Outcome::Rejected));
                    for run in rejected.take(RECENT_ROUNDS) {
                        let Some((name, _)) = self.best_draft(run) else {
                            continue;
                        };
                        let key = format!("accept-{}-{name}", run.attempt);
                        let label = format!("{} 받아들이기", self.place(run));
                        let detail = "이 결과를 그대로 받아들이고 다음 단계로 넘어가요.";
                        ask.options.push(option(&key, label, detail));
                        ask.accepts.insert(key, (run.id, name.to_owned()));
                    }
                }
            }
        }
        ask
    }

    fn best_draft<'a>(&self, run: &'a Run) -> Option<(&'a str, Option<usize>)> {
        let saw = |by: &&Run| by.input.refs.iter().any(|r| r.run_id == run.id);
        let judges = self.runs.iter().filter(saw);
        let judged = judges.filter_map(|by| Some((&by.stage_id, &by.verdict.as_ref()?.scores)));
        let latest: BTreeMap<_, _> = judged.filter(|(_, scores)| !scores.is_empty()).collect();
        let score = |name: &str| {
            let scores = latest.values().filter_map(|scores| scores.get(name));
            scores.copied().reduce(|left, right| left + right)
        };
        let names = run.outputs.iter().flatten().rev().map(|draft| &*draft.name);
        let scored = names.map(|name| (name, score(name)));
        scored.max_by_key(|(_, score)| *score)
    }

    fn appeal(&self, board: &Board, stage: &Stage, key: &str, targets: &BTreeSet<Uuid>) -> Ask {
        let name = &stage.name;
        let question = format!("{name} 단계가 다시 만들 수 없는 결과를 지적했어요. 어떻게 할까요?");
        let detail = "지적받은 결과는 그대로 두고 이 단계만 다시 실행해요.";
        let retry = option("retry", "이 단계만 다시", detail);
        let mut ask = Ask::new(question, vec![retry]);
        ask.targets = Some(targets.clone());
        if !targets.is_empty() {
            let detail = "받아들였던 결과를 취소하고 그 결과를 만든 단계부터 다시 실행해요.";
            let remake = option("remake", "받아들인 것을 거두고 다시", detail);
            ask.options.push(remake);
        }
        let mut limits = stage
            .maker()
            .into_iter()
            .flat_map(|maker| maker.on_limit.choices());
        let accept = limits.find(|by| **by == LimitChoice::Accept);
        if let Some((made, draft)) = accept.and_then(|_| self.chosen(board, stage, key)) {
            let accepted = (made.id, draft.name.clone());
            let detail = "지적을 받아들이지 않고 이 단계의 지금 결과로 다음 단계로 넘어가요.";
            ask.options.push(option("accept", "그대로 쓰기", detail));
            ask.accepts.insert("accept".to_owned(), accepted);
        }
        ask.options.push(stop());
        ask
    }

    pub fn round(&self, run: &Run) -> usize {
        let earlier = |old: &&Run| old.beside(run) && old.attempt <= run.attempt && old.worked();
        self.runs.iter().filter(earlier).count()
    }

    fn undone<'a>(&'a self, previous: &'a Run, next: &Run) -> impl Iterator<Item = &'a Run> {
        let kept = self.ancestors(&next.input);
        let left = self.ancestors(&previous.input).into_iter();
        let left = left.filter(move |index| !kept.contains(index));
        let made = std::iter::once(previous).chain(left.map(|index| &self.runs[index]));
        made.filter(|run| run.ended(Outcome::Rejected) && !run.accepted())
    }

    fn returned_to(&self, next: &Run) -> Option<Returned> {
        let made = |run: &&Run| {
            run.beside(next)
                && run.worked()
                && matches!(
                    run.outcome,
                    Some(Outcome::Passed | Outcome::Rejected | Outcome::Failed | Outcome::Errored)
                )
        };
        let rounds: Vec<_> = self.runs.iter().filter(made).chain([next]).collect();
        let mut round = 1;
        let mut valid = 0;
        let mut returned = None;
        for pair in rounds.windows(2) {
            let previous = pair[0];
            if !matches!(previous.outcome, Some(Outcome::Failed | Outcome::Errored))
                && self.undone(previous, pair[1]).next().is_none()
            {
                continue;
            }
            round += 1;
            let reason = self.retry_reason(previous, pair[1]);
            if ["main과 충돌합니다", "CI가 결과 없이", "worktree branch"]
                .iter()
                .any(|prefix| reason.starts_with(prefix))
            {
                continue;
            }
            valid += 1;
            if valid >= RETURN_NOTICE_MIN && pair[1].id == next.id {
                returned = Some(Returned {
                    round,
                    after: previous.attempt,
                    reason,
                });
            }
        }
        returned
    }

    fn retry_reason(&self, previous: &Run, next: &Run) -> String {
        let mut causes = std::iter::once(previous).chain(self.undone(previous, next));
        let reason = causes.find_map(|run| {
            run.failures
                .iter()
                .flatten()
                .rev()
                .flat_map(|failure| &failure.reasons)
                .map(String::as_str)
                .find(|text| !text.trim().is_empty())
        });
        let reason = reason
            .or_else(|| previous.evidence["error"].as_str())
            .or_else(|| previous.evidence["exception"].as_str())
            .or_else(|| {
                let verdict = previous.verdict.as_ref()?;
                if previous.ended(Outcome::Passed) {
                    return None;
                }
                verdict.report["reason"]
                    .as_str()
                    .or(verdict.comment.as_deref())
            })
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| {
                if previous.input_digest != next.input_digest {
                    "앞 단계의 결과가 바뀌었어요"
                } else {
                    "재시도 사유가 기록되지 않았어요"
                }
            });
        let safe = crate::utils::redact::redact_known_secrets(reason);
        safe.trim()
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(180)
            .collect()
    }

    pub fn board_stage(&self, board: &Board) -> Option<&Stage> {
        let stages = &self.definition.stages;
        let mut reserved = None;
        for stage in stages {
            let open = self
                .runs
                .iter()
                .filter(|run| run.stage_id == stage.id && run.open() && run.revoked_at.is_none());
            for run in open {
                let awaiting_seat = run.state == State::Reserved
                    || run.state == State::Consumed && run.started_at.is_none();
                if awaiting_seat && matches!(stage.id.as_str(), "review" | "design_review") {
                    reserved.get_or_insert(stage);
                } else {
                    return Some(stage);
                }
            }
        }
        reserved
            .or_else(|| {
                stages.iter().find(|stage| {
                    board.slots(&stage.id).is_some_and(|slots| {
                        slots
                            .iter()
                            .any(|(key, slot)| self.vacant(board, stage, key, slot))
                    })
                })
            })
            .or_else(|| self.unfinished(board))
    }

    fn unfinished(&self, board: &Board) -> Option<&Stage> {
        let mut stages = self.definition.stages.iter();
        stages.find(|stage| !self.complete(board, stage))
    }

    pub fn stages(&self, board: &Board) -> Vec<StageView> {
        let mut views = Vec::new();
        for stage in &self.definition.stages {
            for key in board.slots(&stage.id).into_iter().flat_map(BTreeMap::keys) {
                let runs = self.runs.iter().filter(|run| run.at(&stage.id, key));
                let latest = runs.clone().next_back();
                let rounds: Vec<_> = runs.filter(|run| run.worked()).collect();
                let state = match latest {
                    _ if self.passed(board, stage, key) => json!("passed"),
                    Some(run) if run.open() && run.executor == Executor::Decision => {
                        json!("needs_decision")
                    }
                    Some(run)
                        if run.ended(Outcome::Passed) && board.made(&stage.id, key).is_none() =>
                    {
                        json!("waiting")
                    }
                    Some(run) => run
                        .outcome
                        .map_or(json!(run.state), |outcome| json!(outcome)),
                    None => json!("waiting"),
                };
                views.push(StageView {
                    id: stage.id.clone(),
                    key: key.clone(),
                    state,
                    started: self
                        .runs
                        .iter()
                        .any(|run| run.at(&stage.id, key) && run.begun()),
                    attempt: rounds.len(),
                    retry_reasons: rounds
                        .windows(2)
                        .map(|pair| self.retry_reason(pair[0], pair[1]))
                        .collect(),
                    duration_ms: latest.and_then(|run| {
                        let end = run.settled_at?;
                        let start = run
                            .started_at
                            .filter(|at| *at < end)
                            .unwrap_or(run.reserved_at);
                        Some((end - start).num_milliseconds().max(0))
                    }),
                    run_id: latest.map(|run| run.id),
                    thread: latest.and_then(|run| run.evidence.get("thread_id").cloned()),
                });
            }
        }
        views
    }
}

fn triage_ask(stage: &Stage) -> Ask {
    let question = format!("{} 실행이 멈췄어요. 어떻게 할까요?", stage.name);
    let detail = "멈춘 실행을 거두고 이 단계를 다시 실행해요.";
    Ask::new(question, vec![option("retry", "다시 시도", detail), stop()])
}
