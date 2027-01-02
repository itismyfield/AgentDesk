mod blame;
mod board;
mod budget;
mod definition;
mod merged;
mod plan;
mod rehearsal;
mod run;
mod screen;
mod settle;
#[cfg(test)]
mod tests;
mod verdict;

pub use board::{Board, Case, SPLIT};
pub use definition::{
    BUDGET_STAGE, Candidate, Catalog, CloudConfig, Criteria, Criterion, Definition, ITEMS,
    LandingRules, OutputKind, Part, Price, Problem, ScreenCheckConfig, Stage, Tool, ToolCall, Use,
    Work, WorkspaceConfig, digest, stage_of,
};
pub(crate) use plan::WAIT_LABELS;
pub use plan::{Desk, PickOrder, PickRequest, Picked, Plan, StageView, WaitReason, Waiting};
pub use run::{
    Artifact, Ask, Draft, Executor, Failure, Input, ItemStatus, Kind, NODE_STRAINED, Outcome, Ref,
    Returned, Run, Spec, State, TOOL_CALLED_AT, TOOL_INTENT, Verdict,
};
pub use screen::screen_report_artifacts;
pub use verdict::{Refusal, goal_met};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
pub enum ProjectStatus {
    #[default]
    Planned,
    Active,
    Archived,
}

impl ProjectStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectStopMode"))]
pub enum StopMode {
    Immediate,
    Finish,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectInput {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub repo: Option<String>,
    pub umbrella_issue: Option<i64>,
    pub status: ProjectStatus,
    pub max_active_items: i32,
    pub decision_agent: Option<String>,
    pub owner_channel_id: Option<String>,
    pub wake_owner: bool,
    pub description: String,
    pub private: bool,
    pub owner_user_id: String,
    pub goals: Vec<Value>,
}

impl Default for ProjectInput {
    fn default() -> Self {
        Self {
            id: String::new(),
            workspace_id: String::new(),
            name: String::new(),
            repo: None,
            umbrella_issue: None,
            status: ProjectStatus::Planned,
            max_active_items: 2,
            decision_agent: None,
            owner_channel_id: None,
            wake_owner: false,
            description: String::new(),
            private: false,
            owner_user_id: "u_owner".to_owned(),
            goals: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemPriority"))]
pub enum Priority {
    #[serde(rename = "0")]
    Now,
    #[serde(rename = "0'")]
    Next,
    #[serde(rename = "1")]
    Normal,
    #[serde(rename = "2")]
    Later,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ItemInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Hold>,
    pub id: String,
    pub title: String,
    pub body: String,
    pub acceptance: Vec<Criterion>,
    pub input: Map<String, Value>,
    pub skip: Vec<String>,
    pub repo: Option<String>,
    pub issue_number: Option<i64>,
    pub closes_issue: bool,
    pub priority: Option<Priority>,
    pub roi: Option<i16>,
    pub level: Option<String>,
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub required_results: Map<String, Value>,
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub reason: String,
    pub expected_control_epoch: Option<i64>,
    pub expected_pipeline_revision: Option<i64>,
    pub expected_revision: Option<i64>,
}

impl From<&str> for Command {
    fn from(reason: &str) -> Self {
        Self {
            reason: reason.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Cancel {
        reason: String,
    },
    Redo {
        stage: String,
        #[serde(default)]
        key: String,
        reason: String,
    },
    Reopen {
        reason: String,
    },
    #[serde(skip_deserializing)]
    Finish {
        reason: String,
    },
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemVersion {
    control_epoch: i64,
    pipeline_revision: i64,
    revision: i64,
}

impl ItemVersion {
    pub(crate) fn values(self) -> (i64, i64, i64) {
        (self.revision, self.control_epoch, self.pipeline_revision)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Move {
    pub to_project: String,
    #[serde(default)]
    pub with: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub required_results: Map<String, Value>,
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemMove"))]
pub struct Moved {
    pub project_id: String,
    pub items: Vec<String>,
    pub detached: Vec<(String, String)>,
    pub dry_run: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomaticWait {
    Retry,
    Quota,
    Scheduled,
    UserTime,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    After {
        at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        automatic: Option<AutomaticWait>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        earlier: Option<Box<Condition>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pending: Option<bool>,
    },
    OwnerDevice {},
    IssueClosed {
        repo: String,
        issue_number: i64,
    },
    ItemReleased {
        uid: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        required_result: Option<String>,
    },
    Deployment {
        run_id: Uuid,
    },
    Decision {
        request_id: Uuid,
        option: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_device: Option<bool>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub reason: String,
    pub text: String,
    pub condition: Option<Condition>,
}
