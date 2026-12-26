use crate::services::discord::text_reply;
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use poise::CreateReply;
use poise::serenity_prelude as serenity;

use crate::services::channel_roles::config_projection::inherited_settings_parent;
use crate::services::cluster::intake_router_hook::{
    EffectiveIntakeRoutingConfig, effective_intake_routing_config,
};
use crate::services::cluster::node_registry::node_supports_intake_provider;
use crate::services::provider::ProviderKind;

use super::super::picker_components::{ephemeral_reply, selected_string_value};
use super::super::{Context, Data, Error, SharedData, check_auth};
use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
use uuid::Uuid;

const NODE_PICKER_CUSTOM_ID: &str = "agentdesk:node-picker";
const NODE_PICKER_RESET_VALUE: &str = "__agentdesk_node_default__";
const NODE_PICKER_TTL: Duration = Duration::from_secs(30 * 60);
const NODE_PICKER_MAX_OPTIONS: usize = 25;

#[derive(Clone)]
struct NodePickerPending {
    owner: serenity::UserId,
    target_channel_id: serenity::ChannelId,
    updated_at: Instant,
    revision: i64,
    operation: Uuid,
    provider: String,
}

#[derive(Clone, Debug)]
struct NodeChoice {
    instance_id: String,
    hostname: Option<String>,
    status: String,
    session_api_routable: bool,
    labels: Vec<String>,
}

static NODE_PICKER_PENDING: LazyLock<dashmap::DashMap<serenity::MessageId, NodePickerPending>> =
    LazyLock::new(dashmap::DashMap::new);

fn prune_node_picker_pending() {
    NODE_PICKER_PENDING.retain(|_, entry| entry.updated_at.elapsed() <= NODE_PICKER_TTL);
}

fn intake_routing_unavailable_message(effective: &EffectiveIntakeRoutingConfig) -> String {
    format!(
        "`/node`는 현재 사용할 수 없습니다. 현재 intake routing mode는 `{}` (source: `{}`)입니다. \
         `cluster.intake_routing.enabled=true` 및 `mode=enforce`로 설정하거나 \
         긴급 시 `ADK_INTAKE_ROUTING_MODE=enforce` override로 실행해야 노드 선택을 저장합니다.",
        effective.mode.as_str(),
        effective.source.as_str()
    )
}

pub(in crate::services::discord) async fn channel_node_override(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> Result<Option<String>, sqlx::Error> {
    let identity = OwnerIdentity::new(provider.as_str(), &channel_id.get().to_string());
    homes::read(pool, &identity)
        .await
        .map(|row| row.and_then(|preference| preference.home_instance_id))
}

async fn inherited_node_override(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> Result<Option<String>, sqlx::Error> {
    match inherited_settings_parent(channel_id) {
        Some((parent, _)) => channel_node_override(pool, provider, parent).await,
        None => Ok(None),
    }
}

#[cfg(unix)]
pub(crate) mod movement;

fn home_write_note(outcome: &WriteOutcome) -> &'static str {
    match outcome {
        WriteOutcome::Applied(_) | WriteOutcome::Reused(_) => "저장했습니다",
        WriteOutcome::Conflict(_) => {
            "저장 여부 미확정입니다. `/node`로 현재 설정을 다시 확인하세요"
        }
    }
}

pub(in crate::services::discord) fn is_node_picker_custom_id(custom_id: &str) -> bool {
    custom_id == NODE_PICKER_CUSTOM_ID
}

fn node_labels(node: &serde_json::Value) -> Vec<String> {
    node.get("labels")
        .and_then(|value| value.as_array())
        .map(|labels| {
            labels
                .iter()
                .filter_map(|value| value.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn node_choice_from_json(node: &serde_json::Value) -> Option<NodeChoice> {
    let instance_id = node
        .get("instance_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())?
        .to_string();
    if instance_id.len() > 100 {
        return None;
    }
    Some(NodeChoice {
        instance_id,
        hostname: node
            .get("hostname")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        status: node
            .get("status")
            .and_then(|value| value.as_str())
            .unwrap_or("unknown")
            .to_string(),
        session_api_routable: node["session_api_routable"].as_bool() == Some(true),
        labels: node_labels(node),
    })
}

async fn list_online_node_choices(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> Result<Vec<NodeChoice>, String> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Err(
            "Postgres pool is unavailable; cluster node registry cannot be read.".to_string(),
        );
    };
    let lease_ttl_secs = crate::config::runtime_config()
        .cluster
        .lease_ttl_secs
        .max(1);
    let mut nodes =
        crate::services::cluster::node_registry::list_worker_nodes(pool, lease_ttl_secs).await?;
    nodes.sort_by(|left, right| {
        let left_id = left
            .get("instance_id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let right_id = right
            .get("instance_id")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        left_id.cmp(right_id)
    });
    Ok(nodes
        .iter()
        .filter(|node| node_supports_intake_provider(node, provider.as_str()))
        .filter_map(node_choice_from_json)
        .take(NODE_PICKER_MAX_OPTIONS - 1)
        .collect())
}

fn node_selection_rejection(
    node: &NodeChoice,
    provider: &ProviderKind,
    channel: u64,
) -> Option<&'static str> {
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
    use crate::services::tui_o::cutover::intake_route::configured_home;
    if node.status != "online" || !node.session_api_routable {
        return Some("선택한 노드가 꺼져 있거나 세션 API 접속점이 없습니다.");
    }
    let home = configured_home(provider.as_str(), channel);
    if match parent_policy(channel) {
        PolicyHost::Hosted {
            endpoint,
            via_parent,
        } => {
            via_parent.is_some()
                || endpoint.execution_node != node.instance_id
                    && (home.is_none()
                        || crate::config::session_hosts::endpoint_on(&endpoint, &node.instance_id)
                            .is_none())
        }
        PolicyHost::Unknown(_) => true,
        PolicyHost::Unconfigured => home.is_some_and(|(_, h, _)| h != node.instance_id),
    } {
        return Some("선택한 컴퓨터에서 이 채널의 세션을 열 수 없습니다.");
    }
    None
}

fn node_option(
    node: &NodeChoice,
    selected_instance_id: Option<&str>,
) -> serenity::CreateSelectMenuOption {
    let label = match node.hostname.as_deref() {
        Some(hostname) if !hostname.trim().is_empty() => {
            format!("{} ({})", hostname.trim(), node.instance_id)
        }
        _ => node.instance_id.clone(),
    };
    let labels = if node.labels.is_empty() {
        "labels: none".to_string()
    } else {
        format!("labels: {}", node.labels.join(", "))
    };
    let option = serenity::CreateSelectMenuOption::new(
        super::super::formatting::truncate_chars(&label, 100),
        node.instance_id.clone(),
    )
    .description(super::super::formatting::truncate_chars(
        &format!("{} · {labels}", node.status),
        100,
    ));
    if selected_instance_id == Some(node.instance_id.as_str()) {
        option.default_selection(true)
    } else {
        option
    }
}

fn build_node_picker_components(
    nodes: &[NodeChoice],
    selected_instance_id: Option<&str>,
) -> Vec<serenity::CreateActionRow> {
    let mut options = vec![
        serenity::CreateSelectMenuOption::new("기본 라우팅", NODE_PICKER_RESET_VALUE)
            .description("채널/에이전트 설정과 로컬 fallback을 사용합니다.")
            .default_selection(selected_instance_id.is_none()),
    ];
    options.extend(
        nodes
            .iter()
            .map(|node| node_option(node, selected_instance_id)),
    );
    let menu = serenity::CreateSelectMenu::new(
        NODE_PICKER_CUSTOM_ID,
        serenity::CreateSelectMenuKind::String { options },
    )
    .placeholder("세션을 시작할 노드 선택")
    .min_values(1)
    .max_values(1);
    vec![serenity::CreateActionRow::SelectMenu(menu)]
}

fn node_summary(
    nodes: &[NodeChoice],
    selected_instance_id: Option<&str>,
    inherited: Option<&str>,
) -> String {
    let current = match (selected_instance_id, inherited) {
        (Some(node), _) => format!("현재 선택: `{node}`"),
        (None, Some(node)) => format!("부모에서 이어받음: `{node}`"),
        (None, None) => "현재 선택: `기본 라우팅`".to_owned(),
    };
    let count = nodes.len();
    format!(
        "{current}\n사용 가능한 intake 노드 {count}개를 찾았습니다. 선택하면 현재 채널과 스레드의 대화를 비우고 다음 글부터 새 세션을 엽니다."
    )
}

/// /node — Pick the cluster node that should run this channel's session
#[poise::command(slash_command, rename = "node")]
pub(in crate::services::discord) async fn cmd_node(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, "/node");
    if ctx.data().provider == ProviderKind::Antigravity {
        text_reply::say(ctx, "agy 채널은 현재 실행 노드를 바꿀 수 없습니다.").await?;
        return Ok(());
    }

    let intake_routing = effective_intake_routing_config();
    if !intake_routing.mode_is_enforce() {
        text_reply::say(ctx, intake_routing_unavailable_message(&intake_routing)).await?;
        return Ok(());
    }

    let channel_id = ctx.channel_id();
    if inherited_settings_parent(channel_id).is_some() {
        text_reply::say(
            ctx,
            "스레드는 부모 채널의 노드를 따릅니다. 부모 채널에서 /node를 실행해 주세요.",
        )
        .await?;
        return Ok(());
    }
    let nodes = match list_online_node_choices(&ctx.data().shared, &ctx.data().provider).await {
        Ok(nodes) => nodes,
        Err(error) => {
            text_reply::say(
                ctx,
                format!("클러스터 노드 목록을 읽을 수 없습니다: {error}"),
            )
            .await?;
            return Ok(());
        }
    };
    if nodes.is_empty() {
        text_reply::say(
            ctx,
            "현재 provider의 intake worker를 광고하는 등록된 cluster node가 없습니다.",
        )
        .await?;
        return Ok(());
    }

    let pool = ctx
        .data()
        .shared
        .pg_pool
        .as_ref()
        .ok_or("shared home requires PG")?;
    let identity = OwnerIdentity::new(ctx.data().provider.as_str(), &channel_id.get().to_string());
    let preference = homes::read(pool, &identity).await?;
    let revision = preference.as_ref().map_or(0, |row| row.revision);
    let selected = preference.and_then(|row| row.home_instance_id);
    let inherited = match selected {
        Some(_) => None,
        None => inherited_node_override(pool, &ctx.data().provider, channel_id).await?,
    };
    let components = build_node_picker_components(&nodes, selected.as_deref());
    let posted = text_reply::send(
        ctx,
        CreateReply::default()
            .content(node_summary(
                &nodes,
                selected.as_deref(),
                inherited.as_deref(),
            ))
            .components(components),
    )
    .await?
    .id()
    .await?;
    prune_node_picker_pending();
    NODE_PICKER_PENDING.insert(
        posted,
        NodePickerPending {
            owner: user_id,
            target_channel_id: channel_id,
            updated_at: Instant::now(),
            revision,
            operation: Uuid::new_v4(),
            provider: ctx.data().provider.as_str().to_owned(),
        },
    );
    Ok(())
}

pub(in crate::services::discord) async fn handle_node_picker_interaction(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    let user_id = component.user.id;
    let user_name = &component.user.name;
    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        return ephemeral_reply(ctx, component, "Not authorized for this bot.").await;
    }

    if data.provider == ProviderKind::Antigravity {
        return ephemeral_reply(
            ctx,
            component,
            "agy 채널은 현재 실행 노드를 바꿀 수 없습니다.",
        )
        .await;
    }

    let message_id = component.message.id;
    let Some(pending) = NODE_PICKER_PENDING
        .get(&message_id)
        .map(|entry| entry.clone())
    else {
        return ephemeral_reply(
            ctx,
            component,
            "이 node picker가 만료됐습니다. `/node`를 다시 실행하세요.",
        )
        .await;
    };
    if Instant::now().duration_since(pending.updated_at) > NODE_PICKER_TTL {
        NODE_PICKER_PENDING.remove(&message_id);
        return ephemeral_reply(
            ctx,
            component,
            "이 node picker가 만료됐습니다. `/node`를 다시 실행하세요.",
        )
        .await;
    }
    if pending.owner != user_id {
        return ephemeral_reply(ctx, component, "패널을 연 사용자만 조작할 수 있습니다.").await;
    }

    let intake_routing = effective_intake_routing_config();
    if !intake_routing.mode_is_enforce() {
        NODE_PICKER_PENDING.remove(&message_id);
        component
            .create_response(
                ctx,
                serenity::CreateInteractionResponse::UpdateMessage(
                    text_reply::response()
                        .content(intake_routing_unavailable_message(&intake_routing))
                        .components(Vec::new()),
                ),
            )
            .await?;
        return Ok(());
    }

    let Some(selected) = selected_string_value(&component.data.kind) else {
        component
            .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
            .await?;
        return Ok(());
    };

    let selected_instance = if selected == NODE_PICKER_RESET_VALUE {
        None
    } else {
        let nodes = match list_online_node_choices(&data.shared, &data.provider).await {
            Ok(nodes) => nodes,
            Err(error) => {
                return ephemeral_reply(
                    ctx,
                    component,
                    format!("클러스터 노드 목록을 다시 확인할 수 없습니다: {error}"),
                )
                .await;
            }
        };
        let Some(node) = nodes.iter().find(|node| node.instance_id == selected) else {
            return ephemeral_reply(
                ctx,
                component,
                "선택한 노드가 현재 provider의 intake worker를 광고하지 않습니다. `/node`를 다시 실행하세요.",
            )
            .await;
        };
        if let Some(reason) =
            node_selection_rejection(node, &data.provider, pending.target_channel_id.get())
        {
            return ephemeral_reply(ctx, component, reason).await;
        }
        Some(selected)
    };

    component
        .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
        .await?;
    let mut cleared = false;
    #[cfg(unix)]
    let result = movement::apply(
        ctx,
        &data.shared,
        &pending,
        selected_instance.as_deref(),
        &mut cleared,
    )
    .await;
    #[cfg(not(unix))]
    let result: anyhow::Result<WriteOutcome> = Err(anyhow::anyhow!("node selection unavailable"));
    let target = selected_instance.as_deref().unwrap_or("기본 라우팅");
    let content = match result {
        Ok(outcome) => format!("`/node` {} · `{target}`", home_write_note(&outcome)),
        Err(error) => {
            tracing::warn!(%error,"node selection refused");
            if cleared {
                "대화는 비웠지만 옮기지 못했어요".to_owned()
            } else {
                "지금 답이 끝난 뒤에 다시 골라 주세요.".to_owned()
            }
        }
    };
    component
        .edit_response(
            ctx,
            serenity::EditInteractionResponse::new()
                .content(content)
                .components(vec![]),
        )
        .await?;
    NODE_PICKER_PENDING.remove(&message_id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ClusterIntakeRoutingMode;
    use crate::services::cluster::intake_router_hook::IntakeRoutingMode;
    use crate::services::cluster::intake_routing_config::IntakeRoutingModeSource;

    #[test]
    fn picker_shared_component_contract() {
        use crate::services::discord::{picker_components, sidecar_interaction};
        use poise::serenity_prelude::ComponentInteractionDataKind::{Button, StringSelect};
        use std::any::{Any, TypeId};

        fn reply_type<F, Fut>(reply: F) -> TypeId
        where
            F: FnOnce(
                    &'static serenity::Context,
                    &'static serenity::ComponentInteraction,
                    String,
                ) -> Fut
                + 'static,
        {
            reply.type_id()
        }

        let shared = (
            picker_components::selected_string_value.type_id(),
            reply_type(picker_components::ephemeral_reply),
        );
        assert_eq!(
            [
                (selected_string_value.type_id(), reply_type(ephemeral_reply)),
                (
                    sidecar_interaction::selected_string_value.type_id(),
                    reply_type(sidecar_interaction::ephemeral_reply),
                ),
            ],
            [shared; 2],
            "both pickers must use the shared component functions"
        );

        for (kind, expected) in [
            (
                StringSelect {
                    values: vec!["first".into(), "second".into()],
                },
                Some("first"),
            ),
            (StringSelect { values: vec![] }, None),
            (Button, None),
        ] {
            assert_eq!(
                picker_components::selected_string_value(&kind).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn node_choice_caps_each_display_field_at_one_hundred_characters() {
        let node = NodeChoice {
            instance_id: "node".into(),
            hostname: Some("가".repeat(110)),
            status: "up".into(),
            session_api_routable: false,
            labels: vec!["나".repeat(110)],
        };
        let option = serde_json::to_value(node_option(&node, None)).unwrap();
        for field in ["label", "description"] {
            assert_eq!(option[field].as_str().unwrap().chars().count(), 100);
        }
        assert_eq!(option["value"], "node");
    }

    #[test]
    fn node_choice_checks_current_status_and_endpoint_before_write() {
        let _hosts =
            crate::config::session_hosts::force_for_test(Some("node-a"), &[(723399, "node-a")]);
        let mut node = node_choice_from_json(&serde_json::json!({
            "instance_id": "node-a", "status": "offline", "session_api_routable": true,
        }))
        .unwrap();
        assert!(node_selection_rejection(&node, &ProviderKind::Claude, 723399).is_some());
        node.status = "online".into();
        node.session_api_routable = false;
        assert!(node_selection_rejection(&node, &ProviderKind::Claude, 723399).is_some());
        node.session_api_routable = true;
        assert!(node_selection_rejection(&node, &ProviderKind::Claude, 723399).is_none());
        node.instance_id = "node-b".into();
        assert!(node_selection_rejection(&node, &ProviderKind::Claude, 723399).is_some());
    }

    #[test]
    fn node_picker_respects_a_home_on_the_preferred_gateway() {
        use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};

        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": "gateway", "gateway_preferred_instance_id": "gateway"},
            "agents": [{"id": "desk", "name": "Desk", "channels": {
                "codex": {"id": "723400", "runtime": "tui", "o_home": "gateway"}
            }}],
            "tui_o": {"writer": {"all_tui": true}}
        })).unwrap();
        let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
        let _hosts = crate::config::session_hosts::force_for_test(Some("gateway"), &[]);
        let rejection = |id: &str| {
            let node = node_choice_from_json(&serde_json::json!({
                "instance_id": id, "status": "online", "session_api_routable": true
            }))
            .unwrap();
            node_selection_rejection(&node, &ProviderKind::Codex, 723400)
        };
        assert!(rejection("gateway").is_none());
        assert!(rejection("worker").is_some());
    }

    #[test]
    fn node_unavailable_message_reports_effective_mode_and_source() {
        let effective = EffectiveIntakeRoutingConfig {
            mode: IntakeRoutingMode::Observe,
            source: IntakeRoutingModeSource::EnvOverride,
            yaml_enabled: true,
            yaml_mode: ClusterIntakeRoutingMode::Enforce,
            env_override: Some("observe"),
            warnings: Vec::new(),
            owner_authority_channel_ids: Vec::new(),
            owner_authority_config_known: true,
            forward_pre_claim_timeout_secs: 12,
            stale_claim_recovery_secs: 60,
            max_attempts_per_message: 5,
            retry_authorization_secs: 300,
        };

        let message = intake_routing_unavailable_message(&effective);
        assert!(message.contains("mode는 `observe`"));
        assert!(message.contains("source: `env_override`"));
        assert!(message.contains("cluster.intake_routing.enabled=true"));
        assert!(message.contains("ADK_INTAKE_ROUTING_MODE=enforce"));
        assert!(!effective.mode_is_enforce());
    }
}

#[cfg(test)]
mod home_pg_tests;

#[cfg(test)]
#[path = "node_snapshot_tests.rs"]
mod snapshot_tests;
