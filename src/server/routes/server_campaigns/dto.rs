use crate::domain::campaign::{
    decision_item::{ApprovalBinding, ApprovalTarget, ForumApproval},
    definition::DefinitionInput,
    workflow_options::ApprovalGate,
};
use serde::Deserialize;

use crate::domain::campaign::model::{ChangeReason, Command, StopMode};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::routes) struct Create {
    pub id: String,
    pub idempotency_key: String,
    pub definition: DefinitionInput,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::routes) struct Edit {
    pub idempotency_key: String,
    pub expected_definition_revision: u64,
    pub definition: DefinitionInput,
    pub change: Option<ChangeReason>,
}

macro_rules! __adk_probe_item_29_1 {
    ($__vis0:vis) => {
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
$__vis0 struct CommandRequest {
    pub idempotency_key: String,
    pub command: PublicCommand,
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_29_1!(pub(in crate::server::routes));
#[cfg(feature = "test-support")]
__adk_probe_item_29_1!(pub);

#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::server::routes) enum PublicCommand {
    Approve {
        expected_definition_revision: u64,
        expected_run: String,
        node_id: String,
        gate: ApprovalGate,
        target: ApprovalTarget,
        policy_hash: String,
        evidence: ForumApproval,
    },
    Start {
        expected_definition_revision: u64,
    },
    Stop {
        expected_definition_revision: u64,
        expected_run: String,
        mode: StopMode,
    },
    Resume {
        expected_definition_revision: u64,
        expected_run: String,
    },
    Retry {
        expected_definition_revision: u64,
        expected_run: String,
        node_id: String,
    },
}

impl PublicCommand {
    pub fn into_domain(self) -> crate::error::AppResult<Command> {
        let revision = match &self {
            Self::Start {
                expected_definition_revision,
            }
            | Self::Approve {
                expected_definition_revision,
                ..
            }
            | Self::Stop {
                expected_definition_revision,
                ..
            }
            | Self::Resume {
                expected_definition_revision,
                ..
            }
            | Self::Retry {
                expected_definition_revision,
                ..
            } => *expected_definition_revision,
        };
        super::protocol::revision(revision)?;
        Ok(match self {
            Self::Approve {
                expected_definition_revision,
                expected_run,
                node_id,
                gate,
                target,
                policy_hash,
                evidence,
            } => Command::ApproveGate {
                binding: Box::new(ApprovalBinding {
                    run_id: expected_run,
                    node_id,
                    gate,
                    definition_revision: expected_definition_revision,
                    target,
                    policy_hash,
                }),
                evidence: Box::new(evidence),
            },
            Self::Start {
                expected_definition_revision,
            } => Command::Start {
                expected_revision: expected_definition_revision,
            },
            Self::Stop {
                expected_definition_revision,
                expected_run,
                mode,
            } => Command::RequestStop {
                expected_revision: expected_definition_revision,
                expected_run,
                mode,
            },
            Self::Resume {
                expected_definition_revision,
                expected_run,
            } => Command::Resume {
                expected_revision: expected_definition_revision,
                expected_run,
            },
            Self::Retry {
                expected_definition_revision,
                expected_run,
                node_id,
            } => Command::PrepareRetry {
                expected_revision: expected_definition_revision,
                expected_run,
                node_id,
            },
        })
    }
}

fn page_size() -> i64 {
    100
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::routes) struct DetailQuery {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::routes) struct ListQuery {
    #[serde(default = "page_size")]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
    #[serde(default)]
    pub view: ListView,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(in crate::server::routes) enum ListView {
    #[default]
    Full,
    /// Per-node and per-run arrays become counts; the detail GET stays full.
    Summary,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::routes) struct EventsQuery {
    #[serde(default = "page_size")]
    pub limit: i64,
    #[serde(default)]
    pub after: i64,
    pub run_id: Option<String>,
}
