//! Ownerless placement: per-agent primary, compatible fallback, and bounded capacity.
use super::*;
use crate::services::cluster::intake_routing::{
    IntakeRouteTarget, LocalRouteReason, candidates_from_worker_nodes_json, pick_intake_target,
};
use crate::services::cluster::{
    attachment_transfer, execution_capacity, intake_routing, readiness,
};

fn preferred_label_dependency_fallback(detail: String) -> IntakeRouterDecision {
    IntakeRouterDecision::RanLocal {
        reason: RanLocalReason::DbErrorFellBackToLocal { detail },
    }
}

pub(super) async fn route_by_preference(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    requirements: &ExecutionRequirements,
    preferred_node: Option<&str>,
) -> IntakeRouterDecision {
    // A per-agent primary opts only this agent into bounded compatible fallback.
    // Agents without it retain the existing global/label routing policy.
    let capacity_aware = preferred_node.is_some() || execution_capacity::automatic_enabled();
    // Resolve agent + preference. NoAgentForChannel is NOT an error —
    // many channels (DMs, ad-hoc cross-bot) have no agent row.
    //
    // #4349: the agent's own `provider` column is deliberately ignored for
    // routing. It is a single value shared by the agent's cc and cdx
    // channels, so on a paired agent it disagrees with the bot that is
    // actually handling this message. `ctx.provider` is that bot.
    let (agent_id, _agent_provider, preferred_labels) =
        match agent_id_and_preferred_labels(pool, ctx.policy_channel_id).await {
            Ok(Some((agent_id, provider, labels))) => (agent_id, provider, labels),
            Ok(None) => {
                if !requirements.is_empty() || preferred_node.is_some() {
                    return required_block(
                        "agent disappeared while validating execution requirements".into(),
                    );
                }
                return apply_observe_mode(
                    ctx.mode,
                    IntakeRouterDecision::RanLocal {
                        reason: RanLocalReason::NoAgentForChannel,
                    },
                );
            }
            Err(error) => {
                if !requirements.is_empty() || preferred_node.is_some() {
                    return required_block(error.to_string());
                }
                return apply_observe_mode(
                    ctx.mode,
                    preferred_label_dependency_fallback(format!("agent lookup: {error}")),
                );
            }
        };

    if preferred_labels.is_empty() && requirements.is_empty() && !capacity_aware {
        return apply_observe_mode(
            ctx.mode,
            IntakeRouterDecision::RanLocal {
                reason: RanLocalReason::AgentHasNoPreference,
            },
        );
    }

    let auth_profile = readiness::expected_auth_profile(ctx.provider, ctx.channel_id, &agent_id);
    let mut waiting_for_first_evidence = false;
    let mut candidates = match crate::services::cluster::node_registry::list_worker_nodes(
        pool,
        worker_heartbeat_lease_secs(),
    )
    .await
    {
        Ok(mut nodes) => {
            if capacity_aware {
                execution_capacity::rank(&mut nodes, preferred_node);
            }
            nodes.retain(|node| {
                if !crate::services::cluster::node_registry::node_supports_intake_request(
                    node,
                    ctx.provider,
                    ctx.preserve_on_cancel,
                ) || (!ctx.attachment_refs.is_empty() && !attachment_transfer::supports(node))
                {
                    return false;
                }
                let mut reasons =
                    readiness::evaluate_declared(node, ctx.provider, &auth_profile).reasons;
                if reasons.is_empty() && preferred_node.is_some() {
                    reasons = readiness::evaluate(
                        node,
                        ctx.provider,
                        &auth_profile,
                        chrono::Utc::now().timestamp_millis(),
                    )
                    .reasons;
                }
                reasons.extend(required_node_reasons(node, requirements));
                if reasons.is_empty() {
                    return true;
                }
                let caps = &node["capabilities"];
                waiting_for_first_evidence |=
                    crate::services::cluster::node_registry::registered_here(node)
                        && reasons.iter().all(|reason| match reason.as_str() {
                            "execution_evidence_missing" => caps
                                .get("execution_readiness")
                                .is_some_and(serde_json::Value::is_null),
                            "intake_poller_stale" => caps["intake_poller"]
                                .as_object()
                                .is_some_and(|polls| !polls.contains_key(ctx.provider)),
                            _ => false,
                        });
                false
            });
            candidates_from_worker_nodes_json(&nodes)
        }
        Err(error) => {
            if !requirements.is_empty() || capacity_aware {
                return required_block(error);
            }
            return apply_observe_mode(
                ctx.mode,
                preferred_label_dependency_fallback(format!("list worker_nodes: {error}")),
            );
        }
    };

    loop {
        let (selection, evidence) = if let Some(primary) = preferred_node {
            intake_routing::pick_preferred_node_target(
                &candidates,
                primary,
                &preferred_labels,
                ctx.leader_instance_id,
            )
        } else if requirements.is_empty() && !capacity_aware {
            pick_intake_target(&candidates, &preferred_labels, ctx.leader_instance_id)
        } else {
            intake_routing::pick_required_intake_target(
                &candidates,
                &preferred_labels,
                ctx.leader_instance_id,
            )
        };
        let selected = audit::Selection::placement(
            &agent_id,
            evidence,
            &preferred_labels,
            !requirements.is_empty(),
            capacity_aware,
        );
        let target = match selection {
            IntakeRouteTarget::Worker { instance_id } => instance_id,
            IntakeRouteTarget::Local { reason } => {
                if (!requirements.is_empty() || capacity_aware)
                    && reason == LocalRouteReason::NoEligibleWorker
                {
                    if waiting_for_first_evidence {
                        return IntakeRouterDecision::Blocked {
                            reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead),
                        };
                    }
                    return required_block("no ready runner has capacity and satisfies the execution requirements; retry when capacity is available".into());
                }
                let reason = match reason {
                    LocalRouteReason::NoEligibleWorker => RanLocalReason::NoEligibleWorker,
                    LocalRouteReason::LeaderIsOnlyEligible => RanLocalReason::LeaderIsOnlyEligible,
                    LocalRouteReason::PreferredNodeIsLeader => RanLocalReason::AgentDefaultIsLeader,
                    LocalRouteReason::NoPreference => unreachable!(
                        "pick_intake_target cannot return no-preference after non-empty preference gate"
                    ),
                };
                return selected.local(pool, ctx, reason).await;
            }
        };

        if ctx.has_nonportable_uploads {
            return apply_observe_mode(
                ctx.mode,
                IntakeRouterDecision::Blocked {
                    reason: IntakeBlockedReason::NonPortableAttachmentRoutedTarget {
                        target_instance_id: target,
                    },
                },
            );
        }

        let decision = route_to_instance(
            pool,
            ctx,
            &target,
            if requirements.is_empty() && !capacity_aware {
                &preferred_labels
            } else {
                &[]
            },
            &agent_id,
            if preferred_node.is_some() {
                ObserveTargetKind::AgentDefault
            } else {
                ObserveTargetKind::PreferredLabels
            },
            requirements,
        )
        .await;
        if capacity_aware
            && matches!(&decision, IntakeRouterDecision::Blocked {
        reason: IntakeBlockedReason::RoutingDependencyFailed { detail }
    } if detail == execution_capacity::EXHAUSTED)
        {
            candidates.retain(|candidate| candidate.instance_id != target);
            continue;
        }
        return selected.record(pool, ctx, decision).await;
    }
}

pub(super) async fn route_node_override_without_owner(
    pool: &PgPool,
    ctx: &IntakeRouterContext<'_>,
    target: &str,
    requirements: &ExecutionRequirements,
) -> IntakeRouterDecision {
    let (agent_id, _agent_provider, _) =
        match agent_id_and_preferred_labels(pool, ctx.policy_channel_id).await {
            Ok(Some((agent_id, provider, labels))) => (agent_id, provider, labels),
            Ok(None) => (String::new(), String::new(), Vec::new()),
            Err(error) => {
                return apply_observe_mode(
                    ctx.mode,
                    IntakeRouterDecision::Blocked {
                        reason: IntakeBlockedReason::RoutingDependencyFailed {
                            detail: format!("agent lookup for node override: {error}"),
                        },
                    },
                );
            }
        };

    if let Some(blocked) = check_required_target(pool, ctx, target, requirements).await {
        return blocked;
    }
    let selected = audit::Selection::fixed(
        Some(&agent_id),
        "explicit_node_override",
        !requirements.is_empty(),
    );
    if target == ctx.leader_instance_id {
        return selected
            .local(pool, ctx, RanLocalReason::NodeOverrideIsLeader)
            .await;
    }

    if ctx.has_nonportable_uploads {
        return apply_observe_mode(
            ctx.mode,
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::NonPortableAttachmentRoutedTarget {
                    target_instance_id: target.to_string(),
                },
            },
        );
    }

    let nodes = match crate::services::cluster::node_registry::list_worker_nodes(
        pool,
        worker_heartbeat_lease_secs(),
    )
    .await
    {
        Ok(nodes) => nodes,
        Err(_) => {
            return apply_observe_mode(
                ctx.mode,
                IntakeRouterDecision::Blocked {
                    reason: IntakeBlockedReason::OverrideUnavailable {
                        target_instance_id: target.to_string(),
                    },
                },
            );
        }
    };
    let target_online = nodes.iter().any(|node| {
        node.get("instance_id").and_then(|value| value.as_str()) == Some(target)
            && node
                .get("status")
                .and_then(|value| value.as_str())
                .is_some_and(|status| status.eq_ignore_ascii_case("online"))
            && crate::services::cluster::node_registry::node_supports_intake_request(
                node,
                ctx.provider,
                ctx.preserve_on_cancel,
            )
    });
    if !target_online {
        return apply_observe_mode(
            ctx.mode,
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::OverrideUnavailable {
                    target_instance_id: target.to_string(),
                },
            },
        );
    }

    let required_labels: Vec<String> = Vec::new();
    let decision = route_to_instance(
        pool,
        ctx,
        target,
        &required_labels,
        &agent_id,
        ObserveTargetKind::NodeOverride,
        requirements,
    )
    .await;
    selected.record(pool, ctx, decision).await
}
