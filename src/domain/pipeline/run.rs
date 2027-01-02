use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::definition::{
    Candidate, Criterion, DEFAULT_CLASS, Definition, LandingRules, OutputKind, Stage, ToolCall,
    WorkspaceConfig,
};
use crate::domain::decision_options::AskOption;

pub const TOOL_INTENT: &str = "tool_intent";
pub const NODE_STRAINED: &str = "node_strained";
pub const TOOL_CALLED_AT: &str = "tool_called_at";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRunKind"))]
pub enum Kind {
    #[default]
    Work,
    Skip,
    Limit,
    Ask,
    Triage,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRunState"))]
pub enum State {
    #[default]
    Reserved,
    Consumed,
    Started,
    Unknown,
    Settled,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRunOutcome"))]
pub enum Outcome {
    Passed,
    Rejected,
    Failed,
    Errored,
    Superseded,
    Cancelled,
    NotStarted,
    NotSkipped,
    NeedsDecision,
    Granted,
    Stopped,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemStatus"))]
pub enum ItemStatus {
    #[default]
    Draft,
    Waiting,
    Ready,
    Running,
    NeedsDecision,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemSpec"))]
pub struct Spec {
    pub body: String,
    pub acceptance: Vec<Criterion>,
    pub input: Value,
    pub skip: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectArtifact"))]
pub struct Artifact {
    pub kind: OutputKind,
    pub hash: String,
    pub value: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectDraft"))]
pub struct Draft {
    pub name: String,
    pub outputs: BTreeMap<String, Artifact>,
    pub preview: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRef"))]
pub struct Ref {
    pub stage: String,
    pub key: String,
    pub output: String,
    pub hash: String,
    pub run_id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScreenItem {
    pub(super) id: String,
    pub(super) check: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScreenSource {
    pub(super) check_run: Uuid,
    pub(super) confirm_run: Uuid,
    pub(super) head: String,
    pub(super) repo: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScreenTarget {
    pub(super) land_run: Uuid,
    pub(super) pr: u64,
    pub(super) head: String,
    pub(super) reference: Ref,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ScreenMode {
    Observe,
    None,
    Inherit,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScreenRequest {
    pub(super) version: u8,
    pub(super) mode: ScreenMode,
    pub(super) review_run: Uuid,
    pub(super) root_review_run: Uuid,
    pub(super) manifest: String,
    pub(super) target: ScreenTarget,
    pub(super) items: Vec<ScreenItem>,
    pub(super) source: Option<ScreenSource>,
    pub(super) tool_digest: String,
    pub(super) check_run: Option<Uuid>,
    pub(super) confirm_run: Option<Uuid>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectAsk"))]
pub struct Ask {
    pub question: String,
    pub options: Vec<AskOption>,
    pub targets: Option<BTreeSet<Uuid>>,
    pub accepts: BTreeMap<String, (Uuid, String)>,
    pub caps: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRunInput"))]
pub struct Input {
    pub refs: Vec<Ref>,
    pub element: Option<Value>,
    pub candidates: Vec<String>,
    pub ask: Option<Ask>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRunExecutor"))]
pub enum Executor {
    Agent(Candidate),
    Tool(ToolCall),
    #[default]
    Decision,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Returned {
    pub round: usize,
    pub after: i32,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRunFailure"))]
pub struct Failure {
    pub class: String,
    pub keys: Vec<String>,
    pub reasons: Vec<String>,
    pub tests: Vec<String>,
    pub from: Option<Uuid>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRunVerdict"))]
pub struct Verdict {
    pub scores: BTreeMap<String, usize>,
    pub passing: Vec<String>,
    pub choice: Option<String>,
    pub comment: Option<String>,
    pub restarts: Vec<(String, String, i32)>,
    pub report: Value,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectRun"))]
pub struct Run {
    pub id: Uuid,
    pub item_uid: Uuid,
    pub pipeline_revision_id: Uuid,
    pub stage_id: String,
    pub instance_key: String,
    pub attempt: i32,
    pub kind: Kind,
    pub target_run_id: Option<Uuid>,
    pub input_digest: String,
    pub input: Input,
    pub executor: Executor,
    pub control_epoch: i64,
    pub state: State,
    pub node_id: Option<String>,
    pub evidence: Value,
    pub handle: Option<Value>,
    pub resource: Option<String>,
    pub resource_held: bool,
    pub batch_id: Option<Uuid>,
    pub estimate_usd: Option<f64>,
    pub cost_usd: Option<f64>,
    pub outcome: Option<Outcome>,
    pub outputs: Option<Vec<Draft>>,
    pub picked: Option<String>,
    pub accepted_by: Option<Uuid>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub verdict: Option<Verdict>,
    pub failures: Option<Vec<Failure>>,
    pub check_after: Option<DateTime<Utc>>,
    pub deadline_at: Option<DateTime<Utc>>,
    pub reserved_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub settled_at: Option<DateTime<Utc>>,
}

impl Ask {
    pub(super) fn new(question: String, options: Vec<AskOption>) -> Self {
        Self {
            question,
            options,
            ..Self::default()
        }
    }
}

impl Failure {
    pub(super) fn new(from: Option<Uuid>, reason: &str) -> Self {
        Self {
            class: DEFAULT_CLASS.to_owned(),
            reasons: vec![reason.to_owned()],
            from,
            ..Self::default()
        }
    }
}

impl Executor {
    pub fn landing_rules<'a>(&self, by: &'a WorkspaceConfig) -> Option<&'a LandingRules> {
        let tool = self.tool()?;
        by.landing_rules
            .as_ref()
            .filter(|rules| rules.tools.contains(tool))
    }

    pub fn tool(&self) -> Option<&String> {
        match self {
            Self::Tool(call) => Some(&call.tool),
            Self::Agent(_) | Self::Decision => None,
        }
    }
}

impl Run {
    pub fn failure_limit(&self) -> bool {
        self.kind == Kind::Limit
            && matches!(&self.input.ask, Some(ask) if ask.targets.is_none() && ask.caps.is_empty())
    }

    pub fn at(&self, stage: &str, key: &str) -> bool {
        self.stage_id == stage && self.instance_key == key
    }

    pub fn beside(&self, other: &Run) -> bool {
        self.at(&other.stage_id, &other.instance_key)
    }

    pub fn open(&self) -> bool {
        self.state != State::Settled
    }

    pub(super) fn fits(&self, digest: &str) -> bool {
        self.input_digest.is_empty() || self.input_digest == digest
    }

    pub fn accepted(&self) -> bool {
        self.accepted_by.is_some() && self.revoked_at.is_none()
    }

    pub(super) fn accept(&mut self, by: Uuid, draft: String) {
        self.accepted_by = Some(by);
        self.revoked_at = None;
        self.picked = Some(draft);
    }

    pub(super) fn sent_back_by_person(&self) -> bool {
        let mut failures = self.failures.iter().flatten();
        let asked = self.revoked_at.is_some() || failures.any(|by| by.from.is_none());
        self.ended(Outcome::Rejected) && !self.accepted() && asked
    }

    pub fn taken_as_best(&self) -> bool {
        self.accepted() && self.accepted_by == Some(self.id)
    }

    pub fn ended(&self, outcome: Outcome) -> bool {
        self.outcome == Some(outcome)
    }

    pub fn stop_reason(&self) -> Option<String> {
        let verdict = self.verdict.as_ref();
        let Some((verdict, key)) = verdict.and_then(|by| Some((by, by.choice.as_ref()?))) else {
            return self.evidence["error"].as_str().map(str::to_owned);
        };
        let mut options = self.input.ask.iter().flat_map(|ask| &ask.options);
        let option = options.find(|by| by.key.as_ref().unwrap_or(&by.label) == key)?;
        let said = [Some(&*option.label), verdict.comment.as_deref()];
        Some(said.into_iter().flatten().collect::<Vec<_>>().join(": "))
    }

    pub fn begun(&self) -> bool {
        let called = (self.agent().is_none() || self.cloud().is_some())
            && self.evidence[TOOL_INTENT] == true;
        let asked = self.executor == Executor::Decision;
        let ended = !self.open() && !self.voided();
        self.kind != Kind::Skip && (ended || called || asked || self.started_at.is_some())
    }

    pub fn answered(&self) -> bool {
        self.ended(Outcome::Granted) || self.ended(Outcome::Stopped) && self.revoked_at.is_none()
    }

    pub fn voided(&self) -> bool {
        use Outcome::{Cancelled, NotStarted, Superseded};
        matches!(self.outcome, Some(Cancelled | NotStarted | Superseded))
    }

    pub fn provider_wait(&self) -> Option<super::WaitReason> {
        use super::WaitReason;
        if !self.ended(Outcome::NotStarted) {
            return None;
        }
        let report = &self.verdict.as_ref()?.report;
        if report["limited"] == true {
            return Some(WaitReason::ProviderLimited);
        }
        serde_json::from_value(report.get("provider_wait")?.clone()).ok()
    }

    pub(super) fn withdrew_at_limit(&self) -> bool {
        self.started_at.is_some() && self.provider_wait().is_some()
    }

    pub fn worked(&self) -> bool {
        self.kind == Kind::Work && !self.voided()
    }

    pub fn excused(&self) -> bool {
        self.flagged()
            && self
                .verdict
                .as_ref()
                .is_some_and(|verdict| verdict.report["status"] == "exception")
    }

    pub fn waiting_resource(&self) -> Option<&str> {
        if self.state == State::Reserved {
            self.evidence["waiting_resource"].as_str()
        } else {
            None
        }
    }

    pub fn session_waits(&self, now: DateTime<Utc>) -> bool {
        matches!(
            self.state,
            State::Consumed | State::Started | State::Unknown
        ) && self.evidence["waiting_until"]
            .as_str()
            .and_then(|at| at.parse::<DateTime<Utc>>().ok())
            .is_some_and(|until| until > now)
    }

    pub fn leave_session_line(&mut self) {
        if let Some(fields) = self.evidence.as_object_mut()
            && fields.remove("waiting_until").is_some()
        {
            for name in ["waiting_resource", "waiting_since", NODE_STRAINED] {
                fields.remove(name);
            }
        }
    }

    pub fn occupies_item_seat(&self) -> bool {
        self.agent().is_some() && self.underway()
    }

    pub fn cloud(&self) -> Option<&str> {
        self.agent()?;
        self.node_id
            .as_deref()?
            .strip_prefix("cloud:")
            .filter(|name| !name.is_empty())
    }

    pub fn release_cloud_before_start(&mut self, why: &str) -> bool {
        if self.cloud().is_none()
            || !matches!(self.state, State::Reserved | State::Consumed)
            || self.started_at.is_some()
            || self.handle.is_some()
            || self.evidence[TOOL_INTENT] == true
            || self.evidence["cancel"] == true
        {
            return false;
        }
        let Some(node) = self.node_id.take() else {
            return false;
        };
        let mut avoid = self.evidence["cloud_avoid"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let node = Value::String(node);
        if !avoid.contains(&node) {
            avoid.push(node);
        }
        if let Some(fields) = self.evidence.as_object_mut() {
            for key in [
                "token",
                "cloud_lease",
                "cloud_base",
                "cloud_repo",
                "cloud_item",
                "cloud_driver",
                "cloud_assigned_at",
                "cloud_sent_at",
                "cloud_result",
                "cloud_project",
                "cloud_item_id",
                "cloud_issue",
            ] {
                fields.remove(key);
            }
        }
        self.evidence["cloud_avoid"] = Value::Array(avoid);
        self.evidence["cloud_fallback"] = Value::String(why.to_owned());
        self.state = State::Reserved;
        self.check_after = None;
        self.deadline_at = None;
        self.resource_held = false;
        self.batch_id = None;
        true
    }

    pub fn cloud_leased(&self, now: DateTime<Utc>) -> bool {
        self.cloud().is_some()
            && self.open()
            && self.state != State::Reserved
            && self.evidence["cloud_lease"] == true
            && self.check_after.is_some_and(|until| until > now)
    }

    pub fn holds_cloud_lease(&self, claim: &Run, now: DateTime<Utc>) -> bool {
        self.cloud_leased(now)
            && claim.evidence["cloud_lease"] == true
            && self.id == claim.id
            && self.pipeline_revision_id == claim.pipeline_revision_id
            && self.control_epoch == claim.control_epoch
            && self.node_id == claim.node_id
            && self.check_after == claim.check_after
            && self.evidence["token"].is_string()
            && self.evidence["token"] == claim.evidence["token"]
    }

    pub fn underway(&self) -> bool {
        if self.cloud().is_some() && self.open() && self.state != State::Reserved {
            return true;
        }
        self.executor != Executor::Decision
            && self.open()
            && self.state != State::Unknown
            && self.check_after.is_none()
            && !self.excused()
    }

    pub fn flagged(&self) -> bool {
        self.open() && !self.evidence["exception"].is_null()
    }

    pub fn chose(&self, choice: &str) -> bool {
        let verdict = self.verdict.as_ref();
        verdict.is_some_and(|verdict| verdict.choice.as_deref() == Some(choice))
    }

    pub fn external_action(&self) -> bool {
        (self.cloud().is_some() && self.open() && self.state != State::Reserved)
            || matches!(&self.executor, Executor::Tool(_))
                && self.started_at.is_some()
                && self.handle.is_some()
    }

    pub fn agent(&self) -> Option<&Candidate> {
        match &self.executor {
            Executor::Agent(by) => Some(by),
            _ => None,
        }
    }

    pub fn review_commit(&self, target: &str) -> Option<&str> {
        let matches = |r: &&Ref| r.stage == target && r.hash.len() == 40;
        self.input.refs.iter().find(matches).map(|r| &*r.hash)
    }

    pub fn builds(&self, definition: &Definition) -> bool {
        let stage = definition.stage(&self.stage_id);
        self.kind == Kind::Work && self.agent().is_some() && stage.is_some_and(Stage::commits)
    }

    pub(super) fn products(&self) -> impl Iterator<Item = &BTreeMap<String, Artifact>> {
        self.outputs.iter().flatten().map(|draft| &draft.outputs)
    }

    pub(super) fn refs(&self, draft: &Draft) -> impl Iterator<Item = Ref> {
        draft.outputs.iter().map(|(output, artifact)| Ref {
            stage: self.stage_id.clone(),
            key: self.instance_key.clone(),
            output: output.clone(),
            hash: artifact.hash.clone(),
            run_id: self.id,
        })
    }
}
