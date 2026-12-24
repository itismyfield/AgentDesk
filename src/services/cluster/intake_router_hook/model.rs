use crate::db::intake_outbox::InsertPendingPayload;
use crate::db::intake_outbox_status::IntakeOutboxStatus;
use crate::services::cluster::intake_routing_config::IntakeRoutingMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntakeRoutingBasis {
    LiveForeignOwner,
    NodeOverride,
    AgentDefault,
    PreferredLabels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedSessionOwner {
    NoOwner,
    LiveLocal,
    LiveForeign,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntakeRouterDecision {
    RanLocal {
        reason: RanLocalReason,
    },
    Observed {
        outcome: ObservedIntakeOutcome,
    },
    Forwarded {
        target_instance_id: String,
        outbox_id: i64,
        basis: IntakeRoutingBasis,
    },
    SkippedDuplicate {
        resolved_owner: ResolvedSessionOwner,
    },
    DeferredOpenRoute {
        target_instance_id: String,
        open_route_status: Option<IntakeOutboxStatus>,
        open_route_id: Option<i64>,
        open_route_age_secs: Option<u64>,
        resolved_owner: ResolvedSessionOwner,
    },
    Blocked {
        reason: IntakeBlockedReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObservedIntakeOutcome {
    WouldKeepLocalExistingOwner,
    WouldForwardLiveForeignOwner {
        target_instance_id: String,
    },
    WouldAssignNoOwnerToTarget {
        target_instance_id: String,
    },
    WouldKeepNoOwnerLocal {
        reason: RanLocalReason,
    },
    WouldSkipDuplicate {
        resolved_owner: ResolvedSessionOwner,
    },
    WouldDeferOpenRoute {
        target_instance_id: String,
        resolved_owner: ResolvedSessionOwner,
    },
    WouldBlock {
        reason: IntakeBlockedReason,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntakeBlockedReason {
    Transient(TransientIntake),
    OwnerLookupFailed { detail: String },
    StaleSessionOwners { instance_ids: Vec<String> },
    ConflictingLiveSessionOwners { instance_ids: Vec<String> },
    OwnerProtocolIncompatible { instance_id: String },
    OverrideUnavailable { target_instance_id: String },
    NonPortableAttachmentForeignOwner { owner_instance_id: String },
    NonPortableAttachmentRoutedTarget { target_instance_id: String },
    AttachmentUnavailable { detail: String },
    RoutingDependencyFailed { detail: String },
    RemoteOWriter { owner_instance_id: String },
    ExternalSessionUnbound,
    RoutedInputChanged,
}

impl IntakeBlockedReason {
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            Self::NonPortableAttachmentForeignOwner { .. }
                | Self::NonPortableAttachmentRoutedTarget { .. }
                | Self::AttachmentUnavailable { .. }
                | Self::ExternalSessionUnbound
                | Self::RoutedInputChanged
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransientIntake {
    GatewayLease,
    ExecutionRead,
    WriterStarting,
    Postgres(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RanLocalReason {
    HookDisabled,
    AgentHasNoPreference,
    NoEligibleWorker,
    LeaderIsOnlyEligible,
    AgentDefaultIsLeader,
    DbErrorFellBackToLocal { detail: String },
    DisabledButPreferenceSet,
    NoAgentForChannel,
    NodeOverrideIsLeader,
    NodeOverrideRoutingDisabled,
    LiveSessionOwnerIsLocal,
}

#[derive(Clone, Debug)]
pub struct IntakeRouterContext<'a> {
    pub mode: IntakeRoutingMode,
    pub leader_instance_id: &'a str,
    pub provider: &'a str,
    pub channel_id: &'a str,
    pub policy_channel_id: &'a str,
    pub user_msg_id: &'a str,
    pub replay_source_message_ids: Option<&'a [String]>,
    pub request_owner_id: &'a str,
    pub request_owner_name: Option<&'a str>,
    pub user_text: &'a str,
    pub reply_context: Option<&'a str>,
    pub has_reply_boundary: bool,
    pub dm_hint: Option<bool>,
    pub turn_kind: &'a str,
    pub merge_consecutive: bool,
    pub reply_to_user_message: bool,
    pub defer_watcher_resume: bool,
    pub wait_for_completion: bool,
    pub preserve_on_cancel: bool,
    pub node_override_instance_id: Option<&'a str>,
    pub has_nonportable_uploads: bool,
    pub attachment_refs: &'a [crate::services::cluster::attachment_transfer::uploads::BundleRef],
}

pub(super) type OpenRouteLookupRow = (i64, String, String, IntakeOutboxStatus, Option<i64>);

pub(super) fn open_route_decision(
    route: OpenRouteLookupRow,
    user_msg_id: &str,
    resolved_owner: ResolvedSessionOwner,
) -> IntakeRouterDecision {
    let (id, target_instance_id, message, status, age) = route;
    if message == user_msg_id {
        return IntakeRouterDecision::SkippedDuplicate { resolved_owner };
    }
    IntakeRouterDecision::DeferredOpenRoute {
        target_instance_id,
        open_route_id: Some(id),
        open_route_status: Some(status),
        open_route_age_secs: age.map(|age| age.max(0) as u64),
        resolved_owner,
    }
}

pub(super) fn build_payload_for_insert(
    ctx: &IntakeRouterContext<'_>,
    target: &str,
    preferred_labels: &[String],
    agent_id: &str,
) -> InsertPendingPayload {
    InsertPendingPayload {
        execution_requirements: serde_json::json!({}),
        attachment_refs: serde_json::json!(ctx.attachment_refs),
        target_instance_id: target.to_string(),
        forwarded_by_instance_id: ctx.leader_instance_id.to_string(),
        provider: ctx.provider.to_string(),
        required_labels: serde_json::Value::Array(
            preferred_labels
                .iter()
                .map(|s| serde_json::Value::String(s.clone()))
                .collect(),
        ),
        channel_id: ctx.channel_id.to_string(),
        user_msg_id: ctx.user_msg_id.to_string(),
        replay_source_message_ids: ctx.replay_source_message_ids.map(<[String]>::to_vec),
        request_owner_id: ctx.request_owner_id.to_string(),
        request_owner_name: ctx.request_owner_name.map(str::to_string),
        user_text: ctx.user_text.to_string(),
        reply_context: ctx.reply_context.map(str::to_string),
        has_reply_boundary: ctx.has_reply_boundary,
        dm_hint: ctx.dm_hint,
        turn_kind: ctx.turn_kind.to_string(),
        merge_consecutive: ctx.merge_consecutive,
        reply_to_user_message: ctx.reply_to_user_message,
        defer_watcher_resume: ctx.defer_watcher_resume,
        wait_for_completion: ctx.wait_for_completion,
        preserve_on_cancel: ctx.preserve_on_cancel,
        agent_id: agent_id.to_string(),
    }
}

pub(super) fn required_block(detail: String) -> IntakeRouterDecision {
    IntakeRouterDecision::Blocked {
        reason: IntakeBlockedReason::RoutingDependencyFailed { detail },
    }
}

pub(super) fn apply_observe_mode(
    mode: IntakeRoutingMode,
    decision: IntakeRouterDecision,
) -> IntakeRouterDecision {
    if !mode.is_observe() {
        return decision;
    }

    let outcome = match decision {
        IntakeRouterDecision::RanLocal {
            reason: RanLocalReason::LiveSessionOwnerIsLocal,
        } => ObservedIntakeOutcome::WouldKeepLocalExistingOwner,
        IntakeRouterDecision::RanLocal { reason } => {
            ObservedIntakeOutcome::WouldKeepNoOwnerLocal { reason }
        }
        IntakeRouterDecision::SkippedDuplicate { resolved_owner } => {
            ObservedIntakeOutcome::WouldSkipDuplicate { resolved_owner }
        }
        IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id,
            resolved_owner,
            ..
        } => ObservedIntakeOutcome::WouldDeferOpenRoute {
            target_instance_id,
            resolved_owner,
        },
        IntakeRouterDecision::Blocked { reason } => ObservedIntakeOutcome::WouldBlock { reason },
        IntakeRouterDecision::Observed { .. } | IntakeRouterDecision::Forwarded { .. } => {
            unreachable!("observe conversion accepts only a mutation-free routing decision")
        }
    };
    IntakeRouterDecision::Observed { outcome }
}

pub(super) fn open_route_precheck(
    lookup: Result<Option<OpenRouteLookupRow>, sqlx::Error>,
    user_msg_id: &str,
    resolved_owner: ResolvedSessionOwner,
    mode: IntakeRoutingMode,
) -> Option<IntakeRouterDecision> {
    let decision = match lookup {
        Ok(None) => return None,
        Ok(Some(route)) => open_route_decision(route, user_msg_id, resolved_owner),
        Err(error) => required_block(format!("open route lookup: {error}")),
    };
    Some(apply_observe_mode(mode, decision))
}
