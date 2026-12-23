use std::sync::atomic::{AtomicU64, Ordering};

use super::intake_router_hook::{
    IntakeBlockedReason, IntakeRouterDecision, IntakeRoutingBasis, IntakeRoutingMode,
    ObservedIntakeOutcome, RanLocalReason, ResolvedSessionOwner,
};
use super::intake_routing_config::OwnerAuthorityChannelOptIn;

static RECENT_DECISION_COUNT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct IntakeRoutingTelemetry<'a> {
    pub(crate) reason_code: &'static str,
    pub(crate) would_assign_target: Option<&'a str>,
    pub(crate) owner_resolution: &'static str,
    pub(crate) preferred_label_match: &'static str,
}

impl<'a> From<&'a IntakeBlockedReason> for IntakeRoutingTelemetry<'a> {
    fn from(reason: &'a IntakeBlockedReason) -> Self {
        use IntakeBlockedReason::*;

        let (reason_code, owner_resolution, target) = match reason {
            OwnerLookupFailed { .. } => ("owner_lookup_failed", "failed", None),
            StaleSessionOwners { .. } => ("stale_session_owners", "stale", None),
            ConflictingLiveSessionOwners { .. } => {
                ("conflicting_live_session_owners", "conflicting", None)
            }
            OwnerProtocolIncompatible { .. } => {
                ("owner_protocol_incompatible", "incompatible", None)
            }
            OverrideUnavailable { target_instance_id } => (
                "override_unavailable",
                "not_evaluated",
                Some(target_instance_id),
            ),
            NonPortableAttachmentForeignOwner { owner_instance_id } => (
                "nonportable_attachment_foreign_owner",
                "live_foreign",
                Some(owner_instance_id),
            ),
            NonPortableAttachmentRoutedTarget { target_instance_id } => (
                "nonportable_attachment_routed_target",
                "not_evaluated",
                Some(target_instance_id),
            ),
            ExternalSessionUnbound => ("external_session_unbound", "not_evaluated", None),
            AttachmentUnavailable { .. } => ("attachment_unavailable", "not_evaluated", None),
            RoutingDependencyFailed { .. } | Transient(_) => {
                ("routing_dependency_failed", "not_evaluated", None)
            }
            RemoteOWriter { owner_instance_id } => {
                ("remote_o_writer", "live_foreign", Some(owner_instance_id))
            }
        };
        Self {
            reason_code,
            owner_resolution,
            would_assign_target: target.map(String::as_str),
            preferred_label_match: "not_evaluated",
        }
    }
}

fn owner_resolution_code(owner: ResolvedSessionOwner) -> &'static str {
    match owner {
        ResolvedSessionOwner::NoOwner => "no_owner",
        ResolvedSessionOwner::LiveLocal => "live_local",
        ResolvedSessionOwner::LiveForeign => "live_foreign",
    }
}

fn ran_local_telemetry(reason: &RanLocalReason) -> IntakeRoutingTelemetry<'static> {
    let (reason_code, owner_resolution, preferred_label_match) = match reason {
        RanLocalReason::HookDisabled => ("hook_disabled", "not_evaluated", "no_preference"),
        RanLocalReason::DisabledButPreferenceSet => (
            "disabled_but_preference_set",
            "not_evaluated",
            "not_evaluated",
        ),
        RanLocalReason::NoAgentForChannel => ("no_agent_for_channel", "no_owner", "no_preference"),
        RanLocalReason::AgentHasNoPreference => {
            ("agent_has_no_preference", "no_owner", "no_preference")
        }
        RanLocalReason::NoEligibleWorker => {
            ("no_eligible_worker", "no_owner", "no_eligible_worker")
        }
        RanLocalReason::LeaderIsOnlyEligible => {
            ("leader_is_only_eligible", "no_owner", "leader_only")
        }
        RanLocalReason::AgentDefaultIsLeader => {
            ("agent_default_is_leader", "no_owner", "not_evaluated")
        }
        RanLocalReason::DbErrorFellBackToLocal { .. } => {
            ("dependency_fallback", "no_owner", "lookup_failed")
        }
        RanLocalReason::NodeOverrideIsLeader => {
            ("node_override_is_leader", "no_owner", "not_evaluated")
        }
        RanLocalReason::NodeOverrideRoutingDisabled => (
            "node_override_routing_disabled",
            "not_evaluated",
            "not_evaluated",
        ),
        RanLocalReason::LiveSessionOwnerIsLocal => {
            ("live_owner_local", "live_local", "not_evaluated")
        }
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
                reason_code: "live_owner_local",
                would_assign_target: None,
                owner_resolution: "live_local",
                preferred_label_match: "not_evaluated",
            },
            ObservedIntakeOutcome::WouldForwardLiveForeignOwner { target_instance_id } => {
                IntakeRoutingTelemetry {
                    reason_code: "live_owner_foreign",
                    would_assign_target: Some(target_instance_id),
                    owner_resolution: "live_foreign",
                    preferred_label_match: "not_evaluated",
                }
            }
            ObservedIntakeOutcome::WouldAssignNoOwnerToTarget { target_instance_id } => {
                IntakeRoutingTelemetry {
                    reason_code: "no_owner_target_selected",
                    would_assign_target: Some(target_instance_id),
                    owner_resolution: "no_owner",
                    preferred_label_match: "matched_worker",
                }
            }
            ObservedIntakeOutcome::WouldKeepNoOwnerLocal { reason } => ran_local_telemetry(reason),
            ObservedIntakeOutcome::WouldSkipDuplicate { resolved_owner } => {
                IntakeRoutingTelemetry {
                    reason_code: "duplicate_message",
                    would_assign_target: None,
                    owner_resolution: owner_resolution_code(*resolved_owner),
                    preferred_label_match: "not_evaluated",
                }
            }
            ObservedIntakeOutcome::WouldDeferOpenRoute {
                target_instance_id,
                resolved_owner,
            } => IntakeRoutingTelemetry {
                reason_code: "open_route_deferred",
                would_assign_target: Some(target_instance_id),
                owner_resolution: owner_resolution_code(*resolved_owner),
                preferred_label_match: "not_evaluated",
            },
            ObservedIntakeOutcome::WouldBlock { reason } => reason.into(),
        },
        IntakeRouterDecision::Forwarded {
            target_instance_id,
            basis,
            ..
        } => match basis {
            IntakeRoutingBasis::LiveForeignOwner => IntakeRoutingTelemetry {
                reason_code: "live_owner_foreign",
                would_assign_target: Some(target_instance_id),
                owner_resolution: "live_foreign",
                preferred_label_match: "not_evaluated",
            },
            IntakeRoutingBasis::NodeOverride | IntakeRoutingBasis::AgentDefault => {
                IntakeRoutingTelemetry {
                    reason_code: "no_owner_target_selected",
                    would_assign_target: Some(target_instance_id),
                    owner_resolution: "no_owner",
                    preferred_label_match: "not_evaluated",
                }
            }
            IntakeRoutingBasis::PreferredLabels => IntakeRoutingTelemetry {
                reason_code: "no_owner_target_selected",
                would_assign_target: Some(target_instance_id),
                owner_resolution: "no_owner",
                preferred_label_match: "matched_worker",
            },
        },
        IntakeRouterDecision::SkippedDuplicate { resolved_owner } => IntakeRoutingTelemetry {
            reason_code: "duplicate_message",
            would_assign_target: None,
            owner_resolution: owner_resolution_code(*resolved_owner),
            preferred_label_match: "not_evaluated",
        },
        IntakeRouterDecision::DeferredOpenRoute {
            target_instance_id,
            resolved_owner,
            ..
        } => IntakeRoutingTelemetry {
            reason_code: "open_route_deferred",
            would_assign_target: Some(target_instance_id),
            owner_resolution: owner_resolution_code(*resolved_owner),
            preferred_label_match: "not_evaluated",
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
        owner_resolution = telemetry.owner_resolution,
        preferred_label_match = telemetry.preferred_label_match,
        reason_code = telemetry.reason_code,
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
                assert_eq!(telemetry.reason_code, code, "{reason:?}");
                assert_eq!(telemetry.owner_resolution, owner, "{reason:?}");
                assert_eq!(telemetry.would_assign_target, target, "{reason:?}");
                assert_eq!(
                    telemetry.preferred_label_match, "not_evaluated",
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
        assert_eq!(telemetry.reason_code, "conflicting_live_session_owners");
        assert_eq!(telemetry.owner_resolution, "conflicting");
    }
}
