use super::*;
use crate::services::cluster::intake_routing::pick_intake_target;
use crate::services::cluster::{attachment_transfer, readiness};

fn check_uploads(ctx: &Placement<'_>, target: &str) -> Result<(), IntakeRouterDecision> {
    if ctx.has_nonportable_uploads {
        return Err(apply_observe_mode(
            ctx.mode,
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::NonPortableAttachmentRoutedTarget {
                    target_instance_id: target.into(),
                },
            },
        ));
    }
    Ok(())
}

fn preferred_label_dependency_fallback(detail: String) -> IntakeRouterDecision {
    IntakeRouterDecision::RanLocal {
        reason: RanLocalReason::DbErrorFellBackToLocal { detail },
    }
}

pub(super) async fn route_by_preference(
    pool: &PgPool,
    ctx: &Placement<'_>,
    requirements: &ExecutionRequirements,
    preferred_node: Option<&str>,
) -> Resolution {
    let required = !requirements.is_empty();
    let agent_default = preferred_node.is_some();
    let (agent_id, _, preferred_labels) = match ctx.agent(pool).await {
        Ok(Some(agent)) => agent,
        Ok(None) if ctx.command => Default::default(),
        Ok(None) => {
            if required || agent_default {
                return Err(required_block(
                    "agent disappeared while validating execution requirements".into(),
                ));
            }
            return Err(apply_observe_mode(
                ctx.mode,
                IntakeRouterDecision::RanLocal {
                    reason: RanLocalReason::NoAgentForChannel,
                },
            ));
        }
        Err(error) => {
            if ctx.command || required || agent_default {
                return Err(required_block(error.to_string()));
            }
            return Err(apply_observe_mode(
                ctx.mode,
                preferred_label_dependency_fallback(format!("agent lookup: {error}")),
            ));
        }
    };

    if preferred_labels.is_empty() && !required && !agent_default {
        return Err(apply_observe_mode(
            ctx.mode,
            IntakeRouterDecision::RanLocal {
                reason: RanLocalReason::AgentHasNoPreference,
            },
        ));
    }

    let auth_profile = readiness::expected_auth_profile(ctx.provider, ctx.channel_id, &agent_id);
    let mut waiting_for_first_evidence = false;
    let (target, evidence) = match ctx.nodes(pool).await {
        Ok(mut nodes) => {
            nodes.retain(|node| {
                if (agent_default && node["instance_id"].as_str() != preferred_node)
                    || !crate::services::cluster::node_registry::node_supports_intake_request(
                        node,
                        ctx.provider,
                        ctx.preserve_on_cancel,
                    )
                    || (ctx.attachments && !attachment_transfer::supports(node))
                {
                    return false;
                }
                let mut reasons = readiness::placement_readiness(
                    node,
                    ctx.provider,
                    Some(&auth_profile),
                    agent_default,
                )
                .reasons;
                reasons.extend(required_node_reasons(node, requirements));
                if reasons.is_empty() || (ctx.command && agent_default) {
                    return true;
                }
                waiting_for_first_evidence |=
                    readiness::awaiting_first_evidence(node, ctx.provider, &reasons);
                false
            });
            pick_intake_target(
                &nodes,
                &preferred_labels,
                agent_default,
                required,
                ctx.leader_instance_id,
            )
        }
        Err(error) => {
            if ctx.command || required || agent_default {
                return Err(required_block(error));
            }
            return Err(apply_observe_mode(
                ctx.mode,
                preferred_label_dependency_fallback(format!("list worker_nodes: {error}")),
            ));
        }
    };

    let selected = audit::Selection::placement(&agent_id, evidence, &preferred_labels, required);
    if target.is_none() && (required || agent_default) {
        if ctx.command {
            return Err(IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::OverrideUnavailable {
                    target_instance_id: preferred_node.unwrap_or_default().into(),
                },
            });
        }
        if waiting_for_first_evidence {
            return Err(IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::Transient(TransientIntake::ExecutionRead),
            });
        }
        return Err(required_block(
            "no ready runner satisfies the execution requirements; retry when one is ready".into(),
        ));
    }
    let target = match target {
        Some(id) if id != ctx.leader_instance_id => id,
        local => {
            let reason = match local {
                None => RanLocalReason::NoEligibleWorker,
                Some(_) if agent_default => RanLocalReason::AgentDefaultIsLeader,
                Some(_) => RanLocalReason::LeaderIsOnlyEligible,
            };
            return Ok((selected, Destination::Local(reason)));
        }
    };

    check_uploads(ctx, &target)?;
    let labels = if !required && !agent_default {
        preferred_labels
    } else {
        vec![]
    };
    let kind = if agent_default {
        ObserveTargetKind::AgentDefault
    } else {
        ObserveTargetKind::PreferredLabels
    };
    remote(pool, ctx, target, labels, selected, kind, requirements).await
}

pub(super) async fn route_node_override_without_owner(
    pool: &PgPool,
    ctx: &Placement<'_>,
    target: &str,
    requirements: &ExecutionRequirements,
) -> Resolution {
    let selected = ctx
        .fixed_selection(pool, "explicit_node_override", requirements)
        .await?;
    if let Some(blocked) = check_required_target(pool, ctx, target, requirements).await {
        return Err(blocked);
    }
    if target == ctx.leader_instance_id {
        return Ok((
            selected,
            Destination::Local(RanLocalReason::NodeOverrideIsLeader),
        ));
    }

    check_uploads(ctx, target)?;

    let unavailable = || {
        apply_observe_mode(
            ctx.mode,
            IntakeRouterDecision::Blocked {
                reason: IntakeBlockedReason::OverrideUnavailable {
                    target_instance_id: target.into(),
                },
            },
        )
    };
    let nodes = ctx.nodes(pool).await.map_err(|_| unavailable())?;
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
        return Err(unavailable());
    }
    remote(
        pool,
        ctx,
        target.into(),
        vec![],
        selected,
        ObserveTargetKind::NodeOverride,
        requirements,
    )
    .await
}
