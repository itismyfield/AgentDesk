use crate::services::discord::text_reply;
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use poise::CreateReply;
use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::inherited_settings_parent;
use crate::services::cluster::intake_router_hook::{
    EffectiveIntakeRoutingConfig, effective_intake_routing_config,
};
use crate::services::cluster::node_registry::node_supports_intake_provider;

use super::super::picker_components::{ephemeral_reply, private_followup, selected_string_value};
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
    let policy = inherited_settings_parent(channel_id).map_or_else(
        || crate::services::tui_o::cutover::writer_policy_channel(channel_id.get()),
        |(parent, _)| parent.get(),
    );
    let identity = OwnerIdentity::new(provider.as_str(), &policy.to_string());
    homes::read(pool, &identity)
        .await
        .map(|row| row.and_then(|preference| preference.home_instance_id))
}

#[cfg(unix)]
pub(crate) mod movement;

#[derive(Debug, thiserror::Error)]
#[error("{reason} (channel {channel})")]
struct Blocked {
    channel: u64,
    reason: &'static str,
}

const UNCLEAR: &str = "현재 컴퓨터에서 대화를 안전하게 종료할 수 있는지 확인하지 못했어요. 연결과 대기 중인 글을 확인한 뒤 다시 시도해 주세요.";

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

fn node_choice_from_json(node: &serde_json::Value) -> Option<NodeChoice> {
    let instance_id = node["instance_id"].as_str()?.trim();
    if instance_id.is_empty() || instance_id.len() > 100 {
        return None;
    }
    Some(NodeChoice {
        instance_id: instance_id.to_owned(),
        hostname: node["hostname"].as_str().map(str::to_owned),
        status: node["status"].as_str().unwrap_or("unknown").to_owned(),
        session_api_routable: node["session_api_routable"].as_bool() == Some(true),
        labels: node["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|label| label.as_str().map(str::to_owned))
            .collect(),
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
    let nodes =
        crate::services::cluster::node_registry::list_worker_nodes(pool, lease_ttl_secs).await?;
    let mut choices: Vec<_> = nodes
        .iter()
        .filter(|node| node_supports_intake_provider(node, provider.as_str()))
        .filter_map(node_choice_from_json)
        .collect();
    choices.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
    choices.truncate(NODE_PICKER_MAX_OPTIONS - 1);
    Ok(choices)
}

fn default_home(channel: u64) -> Option<String> {
    crate::services::tui_o::cutover::with_boot_channels(|boot| boot?.configured_home(channel))
        .map(|(_, home, _)| home)
        .or_else(crate::config::session_hosts::local_node)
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
                    && (home.is_none() || endpoint.on_node(&node.instance_id).is_none())
        }
        PolicyHost::Unknown(_) => true,
        PolicyHost::Unconfigured => home.is_some_and(|(_, h, _)| h != node.instance_id),
    } {
        return Some(
            "선택한 컴퓨터에 이 채널과 같은 종류의 세션 호스트가 하나로 지정돼 있지 않아요. 다른 컴퓨터를 선택해 주세요.",
        );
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
    let current = selected.as_deref().unwrap_or("기본 라우팅");
    let count = nodes.len();
    let components = build_node_picker_components(&nodes, selected.as_deref());
    let posted = text_reply::send(
        ctx,
        CreateReply::default()
            .content(format!("현재 선택: `{current}` · 노드 {count}개\n선택하면 현재 채널과 스레드의 대화를 비우고 아직 시작하지 않은 글도 새 컴퓨터에서 처리합니다."))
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
        .filter(|entry| {
            entry.updated_at.elapsed() <= NODE_PICKER_TTL
                && entry.target_channel_id == component.channel_id
                && entry.provider == data.provider.as_str()
        })
        .map(|entry| entry.clone())
    else {
        return ephemeral_reply(
            ctx,
            component,
            "이 node picker가 만료됐습니다. `/node`를 다시 실행하세요.",
        )
        .await;
    };
    if pending.owner != user_id {
        return ephemeral_reply(ctx, component, "패널을 연 사용자만 조작할 수 있습니다.").await;
    }

    component
        .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
        .await?;
    let intake_routing = effective_intake_routing_config();
    if !intake_routing.mode_is_enforce() {
        NODE_PICKER_PENDING.remove(&message_id);
        component
            .edit_response(
                ctx,
                text_reply::edit()
                    .content(intake_routing_unavailable_message(&intake_routing))
                    .components(Vec::new()),
            )
            .await?;
        return Ok(());
    }
    let Some(selected) = selected_string_value(&component.data.kind) else {
        return Ok(());
    };

    let channel = pending.target_channel_id.get();
    let selected_instance = (selected != NODE_PICKER_RESET_VALUE).then_some(selected);
    let Some(target) = selected_instance.clone().or_else(|| default_home(channel)) else {
        return private_followup(ctx, component, "이 채널의 기본 컴퓨터를 확인할 수 없어요.").await;
    };
    let nodes = match list_online_node_choices(&data.shared, &data.provider).await {
        Ok(nodes) => nodes,
        Err(_) => {
            return private_followup(ctx, component, "컴퓨터 목록을 확인하지 못했어요.").await;
        }
    };
    let Some(node) = nodes.iter().find(|node| node.instance_id == target) else {
        return private_followup(
            ctx,
            component,
            "선택한 컴퓨터에서 이 채널의 엔진을 실행할 수 없어요. 다른 컴퓨터를 선택해 주세요.",
        )
        .await;
    };
    if let Some(reason) = node_selection_rejection(node, &data.provider, channel) {
        return private_followup(ctx, component, reason).await;
    }

    let mut cleared = false;
    #[cfg(unix)]
    let result = movement::apply(
        adk_discord::services::discord::shared_state::IdleClear(
            &data.shared.provider_http(ctx),
            &data.shared,
        ),
        &pending,
        selected_instance.as_deref(),
        &mut cleared,
    )
    .await;
    #[cfg(not(unix))]
    let result: anyhow::Result<WriteOutcome> = Err(anyhow::anyhow!("node selection unavailable"));
    let content = match result {
        Ok(outcome) => format!("`/node` {} · `{target}`", home_write_note(&outcome)),
        Err(error) => {
            tracing::warn!(channel_id = %pending.target_channel_id, %error, "node selection refused");
            match error.downcast_ref::<Blocked>() {
                _ if cleared => {
                    "대화는 비웠지만 옮기지 못했어요. 노드 상태를 확인해 주세요.".to_owned()
                }
                Some(at) if at.channel != channel => {
                    format!("<#{}> 스레드: {}", at.channel, at.reason)
                }
                at => at.map_or(UNCLEAR, |at| at.reason).to_owned(),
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
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("gateway"),
            &[(723400, "gateway"), (723401, "worker")],
        );
        assert_eq!(rejection("worker"), None);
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
