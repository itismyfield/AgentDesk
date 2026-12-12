use std::sync::atomic::{AtomicU64, Ordering};

use super::intake_router_hook::{
    IntakeBlockedReason, IntakeRouterDecision, IntakeRoutingBasis, IntakeRoutingMode,
    ObservedIntakeOutcome, RanLocalReason, ResolvedSessionOwner,
};
use super::intake_routing_config::OwnerAuthorityChannelOptIn;

static RECENT_DECISION_COUNT: AtomicU64 = AtomicU64::new(0);

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum IntakeRoutingReasonCode {
        HookDisabled => "hook_disabled",
        DisabledButPreferenceSet => "disabled_but_preference_set",
        NoAgentForChannel => "no_agent_for_channel",
        AgentHasNoPreference => "agent_has_no_preference",
        NoEligibleWorker => "no_eligible_worker",
        LeaderIsOnlyEligible => "leader_is_only_eligible",
        AgentDefaultIsLeader => "agent_default_is_leader",
        DependencyFallback => "dependency_fallback",
        NodeOverrideIsLeader => "node_override_is_leader",
        NodeOverrideRoutingDisabled => "node_override_routing_disabled",
        LiveOwnerLocal => "live_owner_local",
        LiveOwnerForeign => "live_owner_foreign",
        NoOwnerTargetSelected => "no_owner_target_selected",
        DuplicateMessage => "duplicate_message",
        OpenRouteDeferred => "open_route_deferred",
        OwnerLookupFailed => "owner_lookup_failed",
        StaleSessionOwners => "stale_session_owners",
        ConflictingLiveSessionOwners => "conflicting_live_session_owners",
        OwnerProtocolIncompatible => "owner_protocol_incompatible",
        OverrideUnavailable => "override_unavailable",
        NonPortableAttachmentForeignOwner => "nonportable_attachment_foreign_owner",
        NonPortableAttachmentRoutedTarget => "nonportable_attachment_routed_target",
        AttachmentUnavailable => "attachment_unavailable",
        RoutingDependencyFailed => "routing_dependency_failed",
        RemoteOWriter => "remote_o_writer",
    }
    pub(crate) fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum OwnerResolutionCode {
        NotEvaluated => "not_evaluated",
        NoOwner => "no_owner",
        LiveLocal => "live_local",
        LiveForeign => "live_foreign",
        Failed => "failed",
        Stale => "stale",
        Conflicting => "conflicting",
        Incompatible => "incompatible",
    }
    fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum PreferredLabelMatchCode {
        NotEvaluated => "not_evaluated",
        NoPreference => "no_preference",
        MatchedWorker => "matched_worker",
        LeaderOnly => "leader_only",
        NoEligibleWorker => "no_eligible_worker",
        LookupFailed => "lookup_failed",
    }
    fn as_str(self) -> &'static str
);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IntakeRoutingTelemetry<'a> {
    pub(crate) reason_code: IntakeRoutingReasonCode,
    pub(crate) would_assign_target: Option<&'a str>,
    pub(crate) owner_resolution: OwnerResolutionCode,
    pub(crate) preferred_label_match: PreferredLabelMatchCode,
}

impl<'a> From<&'a IntakeBlockedReason> for IntakeRoutingTelemetry<'a> {
    fn from(reason: &'a IntakeBlockedReason) -> Self {
        use IntakeBlockedReason::*;
        use IntakeRoutingReasonCode as Code;
        use OwnerResolutionCode::*;

        let (reason_code, owner_resolution, target) = match reason {
            OwnerLookupFailed { .. } => (Code::OwnerLookupFailed, Failed, None),
            StaleSessionOwners { .. } => (Code::StaleSessionOwners, Stale, None),
            ConflictingLiveSessionOwners { .. } => {
                (Code::ConflictingLiveSessionOwners, Conflicting, None)
            }
            OwnerProtocolIncompatible { .. } => {
                (Code::OwnerProtocolIncompatible, Incompatible, None)
            }
            OverrideUnavailable { target_instance_id } => (
                Code::OverrideUnavailable,
                NotEvaluated,
                Some(target_instance_id),
            ),
            NonPortableAttachmentForeignOwner { owner_instance_id } => (
                Code::NonPortableAttachmentForeignOwner,
                LiveForeign,
                Some(owner_instance_id),
            ),
            NonPortableAttachmentRoutedTarget { target_instance_id } => (
                Code::NonPortableAttachmentRoutedTarget,
                NotEvaluated,
                Some(target_instance_id),
            ),
            AttachmentUnavailable { .. } => (Code::AttachmentUnavailable, NotEvaluated, None),
            RoutingDependencyFailed { .. } | Transient(_) => {
                (Code::RoutingDependencyFailed, NotEvaluated, None)
            }
            RemoteOWriter { owner_instance_id } => {
                (Code::RemoteOWriter, LiveForeign, Some(owner_instance_id))
            }
        };
        Self {
            reason_code,
            owner_resolution,
            would_assign_target: target.map(String::as_str),
            preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
        }
    }
}

fn owner_resolution_code(owner: ResolvedSessionOwner) -> OwnerResolutionCode {
    match owner {
        ResolvedSessionOwner::NoOwner => OwnerResolutionCode::NoOwner,
        ResolvedSessionOwner::LiveLocal => OwnerResolutionCode::LiveLocal,
        ResolvedSessionOwner::LiveForeign => OwnerResolutionCode::LiveForeign,
    }
}

fn ran_local_telemetry(reason: &RanLocalReason) -> IntakeRoutingTelemetry<'static> {
    let (reason_code, owner_resolution, preferred_label_match) = match reason {
        RanLocalReason::HookDisabled => (
            IntakeRoutingReasonCode::HookDisabled,
            OwnerResolutionCode::NotEvaluated,
            PreferredLabelMatchCode::NoPreference,
        ),
        RanLocalReason::DisabledButPreferenceSet => (
            IntakeRoutingReasonCode::DisabledButPreferenceSet,
            OwnerResolutionCode::NotEvaluated,
            PreferredLabelMatchCode::NotEvaluated,
        ),
        RanLocalReason::NoAgentForChannel => (
            IntakeRoutingReasonCode::NoAgentForChannel,
            OwnerResolutionCode::NoOwner,
            PreferredLabelMatchCode::NoPreference,
        ),
        RanLocalReason::AgentHasNoPreference => (
            IntakeRoutingReasonCode::AgentHasNoPreference,
            OwnerResolutionCode::NoOwner,
            PreferredLabelMatchCode::NoPreference,
        ),
        RanLocalReason::NoEligibleWorker => (
            IntakeRoutingReasonCode::NoEligibleWorker,
            OwnerResolutionCode::NoOwner,
            PreferredLabelMatchCode::NoEligibleWorker,
        ),
        RanLocalReason::LeaderIsOnlyEligible => (
            IntakeRoutingReasonCode::LeaderIsOnlyEligible,
            OwnerResolutionCode::NoOwner,
            PreferredLabelMatchCode::LeaderOnly,
        ),
        RanLocalReason::AgentDefaultIsLeader => (
            IntakeRoutingReasonCode::AgentDefaultIsLeader,
            OwnerResolutionCode::NoOwner,
            PreferredLabelMatchCode::NotEvaluated,
        ),
        RanLocalReason::DbErrorFellBackToLocal { .. } => (
            IntakeRoutingReasonCode::DependencyFallback,
            OwnerResolutionCode::NoOwner,
            PreferredLabelMatchCode::LookupFailed,
        ),
        RanLocalReason::NodeOverrideIsLeader => (
            IntakeRoutingReasonCode::NodeOverrideIsLeader,
            OwnerResolutionCode::NoOwner,
            PreferredLabelMatchCode::NotEvaluated,
        ),
        RanLocalReason::NodeOverrideRoutingDisabled => (
            IntakeRoutingReasonCode::NodeOverrideRoutingDisabled,
            OwnerResolutionCode::NotEvaluated,
            PreferredLabelMatchCode::NotEvaluated,
        ),
        RanLocalReason::LiveSessionOwnerIsLocal => (
            IntakeRoutingReasonCode::LiveOwnerLocal,
            OwnerResolutionCode::LiveLocal,
            PreferredLabelMatchCode::NotEvaluated,
        ),
    };
    IntakeRoutingTelemetry {
        reason_code,
        would_assign_target: None,
        owner_resolution,
        preferred_label_match,
    }
}

pub(crate) fn telemetry_for_decision(
    decision: &IntakeRouterDecision,
) -> IntakeRoutingTelemetry<'_> {
    match decision {
        IntakeRouterDecision::RanLocal { reason } => ran_local_telemetry(reason),
        IntakeRouterDecision::Observed { outcome } => match outcome {
            ObservedIntakeOutcome::WouldKeepLocalExistingOwner => IntakeRoutingTelemetry {
                reason_code: IntakeRoutingReasonCode::LiveOwnerLocal,
                would_assign_target: None,
                owner_resolution: OwnerResolutionCode::LiveLocal,
                preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
            },
            ObservedIntakeOutcome::WouldForwardLiveForeignOwner { target_instance_id } => {
                IntakeRoutingTelemetry {
                    reason_code: IntakeRoutingReasonCode::LiveOwnerForeign,
                    would_assign_target: Some(target_instance_id),
                    owner_resolution: OwnerResolutionCode::LiveForeign,
                    preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
                }
            }
            ObservedIntakeOutcome::WouldAssignNoOwnerToTarget { target_instance_id } => {
                IntakeRoutingTelemetry {
                    reason_code: IntakeRoutingReasonCode::NoOwnerTargetSelected,
                    would_assign_target: Some(target_instance_id),
                    owner_resolution: OwnerResolutionCode::NoOwner,
                    preferred_label_match: PreferredLabelMatchCode::MatchedWorker,
                }
            }
            ObservedIntakeOutcome::WouldKeepNoOwnerLocal { reason } => ran_local_telemetry(reason),
            ObservedIntakeOutcome::WouldSkipDuplicate { resolved_owner } => {
                IntakeRoutingTelemetry {
                    reason_code: IntakeRoutingReasonCode::DuplicateMessage,
                    would_assign_target: None,
                    owner_resolution: owner_resolution_code(*resolved_owner),
                    preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
                }
            }
            ObservedIntakeOutcome::WouldDeferOpenRoute {
                target_instance_id,
                resolved_owner,
            } => IntakeRoutingTelemetry {
                reason_code: IntakeRoutingReasonCode::OpenRouteDeferred,
                would_assign_target: Some(target_instance_id),
                owner_resolution: owner_resolution_code(*resolved_owner),
                preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
            },
            ObservedIntakeOutcome::WouldBlock { reason } => reason.into(),
        },
        IntakeRouterDecision::Forwarded {
            target_instance_id,
            basis,
            ..
        } => match basis {
            IntakeRoutingBasis::LiveForeignOwner => IntakeRoutingTelemetry {
                reason_code: IntakeRoutingReasonCode::LiveOwnerForeign,
                would_assign_target: Some(target_instance_id),
                owner_resolution: OwnerResolutionCode::LiveForeign,
                preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
            },
            IntakeRoutingBasis::NodeOverride | IntakeRoutingBasis::AgentDefault => {
                IntakeRoutingTelemetry {
                    reason_code: IntakeRoutingReasonCode::NoOwnerTargetSelected,
                    would_assign_target: Some(target_instance_id),
                    owner_resolution: OwnerResolutionCode::NoOwner,
                    preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
                }
            }
            IntakeRoutingBasis::PreferredLabels => IntakeRoutingTelemetry {
                reason_code: IntakeRoutingReasonCode::NoOwnerTargetSelected,
                would_assign_target: Some(target_instance_id),
                owner_resolution: OwnerResolutionCode::NoOwner,
                preferred_label_match: PreferredLabelMatchCode::MatchedWorker,
            },
        },
        IntakeRouterDecision::SkippedDuplicate { resolved_owner } => IntakeRoutingTelemetry {
            reason_code: IntakeRoutingReasonCode::DuplicateMessage,
            would_assign_target: None,
            owner_resolution: owner_resolution_code(*resolved_owner),
            preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
        },
        IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id,
            resolved_owner,
            ..
        } => IntakeRoutingTelemetry {
            reason_code: IntakeRoutingReasonCode::OpenRouteDeferred,
            would_assign_target: Some(target_instance_id),
            owner_resolution: owner_resolution_code(*resolved_owner),
            preferred_label_match: PreferredLabelMatchCode::NotEvaluated,
        },
        IntakeRouterDecision::Blocked { reason } => reason.into(),
    }
}

pub fn record_decision(
    mode: IntakeRoutingMode,
    channel_id: &str,
    user_msg_id: &str,
    authority_channel_opt_in: OwnerAuthorityChannelOptIn,
    decision: &IntakeRouterDecision,
) {
    let telemetry = telemetry_for_decision(decision);
    RECENT_DECISION_COUNT.fetch_add(1, Ordering::Relaxed);
    if let Ok(message) = user_msg_id.parse() {
        crate::logging::intake_stage::mark(message, "route", None);
    }
    tracing::info!(
        event = "intake_routing_decision",
        mode = mode.as_str(),
        channel_id,
        user_msg_id,
        authority_channel_opt_in = authority_channel_opt_in.as_str(),
        authority_scope = "telemetry_and_admission",
        would_assign_target = telemetry.would_assign_target,
        owner_resolution = telemetry.owner_resolution.as_str(),
        preferred_label_match = telemetry.preferred_label_match.as_str(),
        reason_code = telemetry.reason_code.as_str(),
        "[intake_router] routing decision"
    );
}

pub(crate) fn recent_decision_count() -> u64 {
    RECENT_DECISION_COUNT.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_decisions_preserve_routing_telemetry_fields() {
        use super::super::intake_router_hook::TransientIntake;
        use IntakeBlockedReason::*;

        let cases = [
            (
                Transient(TransientIntake::GatewayLease),
                ("routing_dependency_failed", "not_evaluated", None),
            ),
            (
                OwnerLookupFailed {
                    detail: "lookup".into(),
                },
                ("owner_lookup_failed", "failed", None),
            ),
            (
                StaleSessionOwners {
                    instance_ids: vec!["stale".into()],
                },
                ("stale_session_owners", "stale", None),
            ),
            (
                ConflictingLiveSessionOwners {
                    instance_ids: vec!["a".into(), "b".into()],
                },
                ("conflicting_live_session_owners", "conflicting", None),
            ),
            (
                OwnerProtocolIncompatible {
                    instance_id: "old".into(),
                },
                ("owner_protocol_incompatible", "incompatible", None),
            ),
            (
                OverrideUnavailable {
                    target_instance_id: "override".into(),
                },
                ("override_unavailable", "not_evaluated", Some("override")),
            ),
            (
                NonPortableAttachmentForeignOwner {
                    owner_instance_id: "owner".into(),
                },
                (
                    "nonportable_attachment_foreign_owner",
                    "live_foreign",
                    Some("owner"),
                ),
            ),
            (
                NonPortableAttachmentRoutedTarget {
                    target_instance_id: "target".into(),
                },
                (
                    "nonportable_attachment_routed_target",
                    "not_evaluated",
                    Some("target"),
                ),
            ),
            (
                AttachmentUnavailable {
                    detail: "missing".into(),
                },
                ("attachment_unavailable", "not_evaluated", None),
            ),
            (
                RoutingDependencyFailed {
                    detail: "dependency".into(),
                },
                ("routing_dependency_failed", "not_evaluated", None),
            ),
            (
                RemoteOWriter {
                    owner_instance_id: "writer".into(),
                },
                ("remote_o_writer", "live_foreign", Some("writer")),
            ),
        ];
        for (reason, (code, owner, target)) in cases {
            let check = |telemetry: IntakeRoutingTelemetry<'_>| {
                assert_eq!(telemetry.reason_code.as_str(), code, "{reason:?}");
                assert_eq!(telemetry.owner_resolution.as_str(), owner, "{reason:?}");
                assert_eq!(telemetry.would_assign_target, target, "{reason:?}");
                assert_eq!(
                    telemetry.preferred_label_match.as_str(),
                    "not_evaluated",
                    "{reason:?}"
                );
            };
            check(IntakeRoutingTelemetry::from(&reason));
            check(telemetry_for_decision(&IntakeRouterDecision::Observed {
                outcome: ObservedIntakeOutcome::WouldBlock {
                    reason: reason.clone(),
                },
            }));
            check(telemetry_for_decision(&IntakeRouterDecision::Blocked {
                reason: reason.clone(),
            }));
        }
    }

    #[test]
    fn owner_failure_uses_stable_reason_and_resolution_codes() {
        let decision = IntakeRouterDecision::Observed {
            outcome: ObservedIntakeOutcome::WouldBlock {
                reason: IntakeBlockedReason::ConflictingLiveSessionOwners {
                    instance_ids: vec!["worker-a".into(), "worker-b".into()],
                },
            },
        };
        let telemetry = telemetry_for_decision(&decision);
        assert_eq!(
            telemetry.reason_code.as_str(),
            "conflicting_live_session_owners"
        );
        assert_eq!(telemetry.owner_resolution, OwnerResolutionCode::Conflicting);
    }
}
