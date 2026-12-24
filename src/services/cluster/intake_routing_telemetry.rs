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

const NOT_EVALUATED: &str = "not_evaluated";

impl<'a> IntakeRoutingTelemetry<'a> {
    fn new(
        reason_code: &'static str,
        owner_resolution: &'static str,
        preferred_label_match: &'static str,
    ) -> Self {
        Self {
            reason_code,
            would_assign_target: None,
            owner_resolution,
            preferred_label_match,
        }
    }

    fn to(self, target: &'a str) -> Self {
        Self {
            would_assign_target: Some(target),
            ..self
        }
    }
}

fn blocked(reason: &IntakeBlockedReason) -> IntakeRoutingTelemetry<'_> {
    use IntakeBlockedReason::*;

    let codes = |code, owner| IntakeRoutingTelemetry::new(code, owner, NOT_EVALUATED);
    match reason {
        OwnerLookupFailed { .. } => codes("owner_lookup_failed", "failed"),
        StaleSessionOwners { .. } => codes("stale_session_owners", "stale"),
        ConflictingLiveSessionOwners { .. } => {
            codes("conflicting_live_session_owners", "conflicting")
        }
        OwnerProtocolIncompatible { .. } => codes("owner_protocol_incompatible", "incompatible"),
        OverrideUnavailable { target_instance_id } => {
            codes("override_unavailable", NOT_EVALUATED).to(target_instance_id)
        }
        NonPortableAttachmentForeignOwner { owner_instance_id } => {
            codes("nonportable_attachment_foreign_owner", "live_foreign").to(owner_instance_id)
        }
        NonPortableAttachmentRoutedTarget { target_instance_id } => {
            codes("nonportable_attachment_routed_target", NOT_EVALUATED).to(target_instance_id)
        }
        ExternalSessionUnbound => codes("external_session_unbound", NOT_EVALUATED),
        RoutedInputChanged => codes("routed_input_changed", NOT_EVALUATED),
        AttachmentUnavailable { .. } => codes("attachment_unavailable", NOT_EVALUATED),
        RoutingDependencyFailed { .. } | Transient(_) => {
            codes("routing_dependency_failed", NOT_EVALUATED)
        }
        RemoteOWriter { owner_instance_id } => {
            codes("remote_o_writer", "live_foreign").to(owner_instance_id)
        }
    }
}

fn ran_local(reason: &RanLocalReason) -> IntakeRoutingTelemetry<'static> {
    use RanLocalReason::*;

    let (code, owner, label) = match reason {
        HookDisabled => ("hook_disabled", NOT_EVALUATED, "no_preference"),
        DisabledButPreferenceSet => ("disabled_but_preference_set", NOT_EVALUATED, NOT_EVALUATED),
        NoAgentForChannel => ("no_agent_for_channel", "no_owner", "no_preference"),
        AgentHasNoPreference => ("agent_has_no_preference", "no_owner", "no_preference"),
        NoEligibleWorker => ("no_eligible_worker", "no_owner", "no_eligible_worker"),
        LeaderIsOnlyEligible => ("leader_is_only_eligible", "no_owner", "leader_only"),
        AgentDefaultIsLeader => ("agent_default_is_leader", "no_owner", NOT_EVALUATED),
        DbErrorFellBackToLocal { .. } => ("dependency_fallback", "no_owner", "lookup_failed"),
        NodeOverrideIsLeader => ("node_override_is_leader", "no_owner", NOT_EVALUATED),
        NodeOverrideRoutingDisabled => (
            "node_override_routing_disabled",
            NOT_EVALUATED,
            NOT_EVALUATED,
        ),
        LiveSessionOwnerIsLocal => ("live_owner_local", "live_local", NOT_EVALUATED),
    };
    IntakeRoutingTelemetry::new(code, owner, label)
}

fn existing_route(
    code: &'static str,
    owner: ResolvedSessionOwner,
) -> IntakeRoutingTelemetry<'static> {
    let owner = match owner {
        ResolvedSessionOwner::NoOwner => "no_owner",
        ResolvedSessionOwner::LiveLocal => "live_local",
        ResolvedSessionOwner::LiveForeign => "live_foreign",
    };
    IntakeRoutingTelemetry::new(code, owner, NOT_EVALUATED)
}

fn forwarded(target: &str, basis: IntakeRoutingBasis) -> IntakeRoutingTelemetry<'_> {
    let (code, owner, label) = match basis {
        IntakeRoutingBasis::LiveForeignOwner => {
            ("live_owner_foreign", "live_foreign", NOT_EVALUATED)
        }
        IntakeRoutingBasis::NodeOverride | IntakeRoutingBasis::AgentDefault => {
            ("no_owner_target_selected", "no_owner", NOT_EVALUATED)
        }
        IntakeRoutingBasis::PreferredLabels => {
            ("no_owner_target_selected", "no_owner", "matched_worker")
        }
    };
    IntakeRoutingTelemetry::new(code, owner, label).to(target)
}

pub(crate) fn telemetry_for_decision(
    decision: &IntakeRouterDecision,
) -> IntakeRoutingTelemetry<'_> {
    use IntakeRouterDecision::*;
    use ObservedIntakeOutcome::*;

    match decision {
        RanLocal { reason } => ran_local(reason),
        Blocked { reason } => blocked(reason),
        SkippedDuplicate { resolved_owner } => existing_route("duplicate_message", *resolved_owner),
        DeferredOpenRoute {
            target_instance_id,
            resolved_owner,
            ..
        } => existing_route("open_route_deferred", *resolved_owner).to(target_instance_id),
        Forwarded {
            target_instance_id,
            basis,
            ..
        } => forwarded(target_instance_id, *basis),
        Observed { outcome } => match outcome {
            WouldKeepLocalExistingOwner => ran_local(&RanLocalReason::LiveSessionOwnerIsLocal),
            WouldKeepNoOwnerLocal { reason } => ran_local(reason),
            WouldBlock { reason } => blocked(reason),
            WouldSkipDuplicate { resolved_owner } => {
                existing_route("duplicate_message", *resolved_owner)
            }
            WouldDeferOpenRoute {
                target_instance_id,
                resolved_owner,
            } => existing_route("open_route_deferred", *resolved_owner).to(target_instance_id),
            WouldForwardLiveForeignOwner { target_instance_id } => {
                forwarded(target_instance_id, IntakeRoutingBasis::LiveForeignOwner)
            }
            WouldAssignNoOwnerToTarget { target_instance_id } => {
                forwarded(target_instance_id, IntakeRoutingBasis::PreferredLabels)
            }
        },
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
