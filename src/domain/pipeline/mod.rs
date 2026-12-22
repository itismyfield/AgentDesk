mod definition;
mod plan;
mod settle;
mod verdict;

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::decision_options::AskOption;
pub use definition::{
    BUDGET_STAGE, Candidate, Catalog, Criterion, Definition, OutputKind, Price, Problem, Stage,
    Tool, ToolCall, Work,
};
pub use plan::{Board, Case, Desk, Plan, Waiting};
pub use verdict::{Refusal, Report, Status};

pub fn digest(value: &impl Serialize) -> String {
    hex::encode(Sha256::digest(json!(value).to_string()))
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Work,
    Skip,
    Limit,
    Ask,
    Triage,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Reserved,
    Consumed,
    Started,
    Unknown,
    Settled,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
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
pub enum Owner {
    #[default]
    Server,
    Coord,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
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
pub struct Spec {
    pub body: String,
    pub acceptance: Vec<Criterion>,
    pub input: Value,
    #[serde(default)]
    pub skip: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Artifact {
    pub kind: OutputKind,
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Draft {
    pub name: String,
    pub outputs: BTreeMap<String, Artifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Ref {
    pub stage: String,
    pub key: String,
    pub output: String,
    pub hash: String,
    pub run_id: Uuid,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Ask {
    pub question: String,
    pub options: Vec<AskOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<Uuid>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub caps: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Input {
    #[serde(default)]
    pub refs: Vec<Ref>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<Ask>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Executor {
    Agent(Candidate),
    Tool(ToolCall),
    Decision,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Failure {
    pub class: String,
    pub keys: Vec<String>,
    pub reasons: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Uuid>,
}

impl Default for Failure {
    fn default() -> Self {
        Self {
            class: definition::DEFAULT_CLASS.to_owned(),
            keys: Vec::new(),
            reasons: Vec::new(),
            tests: Vec::new(),
            from: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Verdict {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub scores: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub passing: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restarts: Vec<(String, String, i32)>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub report: Value,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Run {
    pub id: Uuid,
    pub item_uid: Uuid,
    pub pipeline_revision_id: Uuid,
    pub stage_id: String,
    pub instance_key: String,
    pub attempt: i32,
    pub kind: Kind,
    pub target_run_id: Option<Uuid>,
    pub owner: Owner,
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

impl Run {
    pub fn at(&self, stage: &str, key: &str) -> bool {
        self.stage_id == stage && self.instance_key == key
    }

    pub fn open(&self) -> bool {
        self.state != State::Settled
    }

    pub fn accepted(&self) -> bool {
        self.accepted_by.is_some() && self.revoked_at.is_none()
    }

    pub fn artifact(&self, output: &str) -> Option<&Artifact> {
        self.outputs.as_ref()?.first()?.outputs.get(output)
    }

    fn reasons(&self) -> impl Iterator<Item = &Failure> {
        self.failures.iter().flatten()
    }
}
