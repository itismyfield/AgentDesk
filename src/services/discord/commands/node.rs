use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::services::chat::a2ui::{DiscordMessage, command::reply};
use poise::serenity_prelude as serenity;
use serde_json::json;

use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::inherited_settings_parent;
use crate::services::cluster::intake_router_hook::effective_intake_routing_config;

use super::super::picker_components::{ephemeral_reply, private_followup, selected_string_value};
use super::super::{Data, Error, check_auth, formatting::Context};
use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
use uuid::Uuid;

const NODE_PICKER_CUSTOM_ID: &str = "agentdesk:node-picker";
const NODE_PICKER_RESET_VALUE: &str = "__agentdesk_node_default__";
const NODE_PICKER_TTL: Duration = Duration::from_secs(30 * 60);

type Picker = (NodePickerPending, Option<(String, MoveInput)>);
static NODE_PICKER_PENDING: LazyLock<dashmap::DashMap<serenity::MessageId, Picker>> =
    LazyLock::new(dashmap::DashMap::new);

fn prune_node_picker_pending() {
    NODE_PICKER_PENDING.retain(|_, entry| entry.0.updated_at.elapsed() <= NODE_PICKER_TTL);
}

#[path = "../../chat/actions/node/choice.rs"]
pub mod choice;
#[path = "../../chat/actions/move_node.rs"]
pub mod movement;
use crate::services::turn_orchestrator::native_settlement::{IdleBlock, MoveInput};
pub(in crate::services::chat) use choice::channel_node_override;
use choice::*;

pub(in crate::services::chat) fn is_node_picker_custom_id(custom_id: &str) -> bool {
    custom_id == NODE_PICKER_CUSTOM_ID || node_picker_target(custom_id).is_some()
}

pub(in crate::services::chat) fn node_picker_target(custom_id: &str) -> Option<&str> {
    custom_id
        .strip_prefix(NODE_PICKER_CUSTOM_ID)?
        .strip_prefix(':')?
        .split(':')
        .next()
}

fn picker_id(operation: Uuid) -> String {
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let tag = super::super::gateway_holder::gateway_instance_tag(&local);
    format!("{NODE_PICKER_CUSTOM_ID}:{tag}:{operation}")
}

fn node_option(
    node: &NodeChoice,
    selected_instance_id: Option<&str>,
) -> serenity::CreateSelectMenuOption {
    let name = node.name();
    let end = super::super::formatting::byte_index_at_discord_message_units(&name, 100);
    let online = node.status == "online";
    let selected = selected_instance_id == Some(node.instance_id.as_str());
    serenity::CreateSelectMenuOption::new(&name[..end], node.instance_id.clone())
        .description(node.offline_reason.unwrap_or(if online {
            "연결됨"
        } else {
            "연결 확인 필요"
        }))
        .default_selection(selected)
}

fn build_node_picker_components(
    nodes: &[NodeChoice],
    operation: Uuid,
    selected_instance_id: Option<&str>,
) -> Vec<serenity::CreateActionRow> {
    let mut options = vec![
        serenity::CreateSelectMenuOption::new("자동 선택", NODE_PICKER_RESET_VALUE)
            .description("채널과 에이전트의 기본 설정을 따라요.")
            .default_selection(selected_instance_id.is_none()),
    ];
    let visible = nodes.iter().take(NODE_PICKER_MAX_OPTIONS - 1);
    options.extend(visible.map(|node| node_option(node, selected_instance_id)));
    let kind = serenity::CreateSelectMenuKind::String { options };
    let menu = serenity::CreateSelectMenu::new(picker_id(operation), kind)
        .placeholder("실행할 컴퓨터 선택")
        .min_values(1)
        .max_values(1);
    vec![serenity::CreateActionRow::SelectMenu(menu)]
}

#[doc = "이 채널에서 대화를 실행할 컴퓨터를 고릅니다"]
#[poise::command(slash_command, rename = "node")]
pub(in crate::services::chat) async fn cmd_node(ctx: Context<'_>) -> Result<(), Error> {
    authorize_command!(ctx, "/node");

    ctx.defer().await?;
    let (shared, provider) = (&ctx.data().shared, &ctx.data().provider);
    let channel_id = ids::channel_id(ctx.channel_id());
    let parent = inherited_settings_parent(channel_id).map(|(id, _)| id);
    let identity = OwnerIdentity::new(provider.as_str(), &parent.unwrap_or(channel_id).to_string());
    let preference = match shared.pg_pool.as_ref() {
        Some(pool) => homes::read(pool, &identity).await.ok(),
        None => None,
    };
    let running = crate::services::chat::actions::diagnostics::reports::diagnostic_keys(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        super::super::mailbox_probe::observed_channel_turn(shared, channel_id).await,
        provider,
        channel_id,
        None,
    )
    .await;
    let registry = registry_nodes(shared.pg_pool.as_ref()).await;
    let name = |id: &str| computer_name(id, registry.as_deref().ok());
    let saved = preference.as_ref().and_then(|p| p.as_ref());
    let selected = saved.and_then(|row| row.home_instance_id.as_deref());
    let setting = match preference.as_ref() {
        None => "읽지 못했어요".into(),
        Some(_) => selected.map_or_else(|| "자동 선택".into(), name),
    };
    let current = name(&running.node);
    let mut text = format!("**실행 컴퓨터 {current}**\n고른 설정 {setting}");
    if registry.as_deref().unwrap_or_default().iter().any(|row| {
        row["instance_id"] == running.node && row["capabilities"]["acp_node_missing"] == true
    }) {
        text.push('\n');
        text.push_str(crate::services::agy_acp::NODE_REQUIRED);
    }
    let nodes = choices(registry.as_deref().unwrap_or_default(), provider);
    let operation = Uuid::new_v4();
    let mut rows = Vec::new();
    use crate::services::session_host::surface_policy::{Relation, known_thread_parent, relation};
    if parent.is_some()
        || known_thread_parent(channel_id).is_some()
        || matches!(relation(channel_id.get()), Relation::Child { .. })
    {
        text.push_str("\n바꾸려면 부모 채널에서 /node를 실행해 주세요.");
    } else if registry.is_err() {
        text.push_str("\n컴퓨터 목록을 읽지 못했어요.");
    } else if !effective_intake_routing_config().mode_is_enforce() {
        text.push_str(&format!("\n{DISABLED}"));
    } else if nodes.is_empty() {
        text.push_str("\n이 AI를 실행할 수 있는 컴퓨터가 없어요.");
    } else if preference.is_some() {
        text.push_str("\n이 채널과 스레드의 대화를 비우고, 보내기 전인 글은 새 컴퓨터로 옮겨요.");
        rows = build_node_picker_components(&nodes, operation, selected);
    }
    let names = nodes.iter().map(NodeChoice::name);
    let details =
        (nodes.len() >= NODE_PICKER_MAX_OPTIONS).then(|| names.collect::<Vec<_>>().join("\n"));
    let editable = !rows.is_empty();
    let posted = reply(ctx, &text, details, rows).await?;
    if !editable {
        return Ok(());
    }
    let revision = saved.map_or(0, |row| row.revision);
    prune_node_picker_pending();
    NODE_PICKER_PENDING.insert(
        posted,
        (
            NodePickerPending {
                owner: ids::user_id(ctx.author().id),
                target_channel_id: channel_id,
                updated_at: Instant::now(),
                revision,
                operation,
                provider: ctx.data().provider.as_str().to_owned(),
            },
            None,
        ),
    );
    Ok(())
}

pub(in crate::services::chat) async fn handle_node_picker_interaction(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    let user_id = ids::user_id(component.user.id);
    let user_name = &component.user.name;
    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        return ephemeral_reply(ctx, component, "이 봇을 사용할 권한이 없어요.").await;
    }

    let message_id = component.message.id;
    let Some((mut pending, confirmation)) = NODE_PICKER_PENDING
        .get(&message_id)
        .filter(|entry| {
            entry.0.updated_at.elapsed() <= NODE_PICKER_TTL
                && entry.0.target_channel_id == ids::channel_id(component.channel_id)
                && entry.0.provider == data.provider.as_str()
        })
        .map(|entry| entry.clone())
    else {
        let expired = "컴퓨터 선택 기한이 지났어요. `/node`를 다시 실행해 주세요.";
        return ephemeral_reply(ctx, component, expired).await;
    };
    if pending.owner != user_id {
        return ephemeral_reply(ctx, component, "패널을 연 사람만 변경할 수 있어요.").await;
    }

    let key = picker_id(pending.operation);
    let action = component.data.custom_id.as_str();
    let keep = action == format!("{key}:keep");
    let selected = match &confirmation {
        Some((selected, _)) if keep || action == format!("{key}:cancel") => Some(selected.clone()),
        None if action == key => selected_string_value(&component.data.kind),
        _ => None,
    };
    let Some(selected) = selected else {
        return ephemeral_reply(ctx, component, "카드가 바뀌었어요. 다시 선택해 주세요.").await;
    };
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
        .await?;
    if NODE_PICKER_PENDING
        .remove_if(&message_id, |_, entry| {
            entry.0.operation == pending.operation
        })
        .is_none()
    {
        return Ok(());
    }
    if keep {
        return finish(ctx, component, "대기 글과 실행 컴퓨터를 그대로 두었어요.").await;
    }
    if !effective_intake_routing_config().mode_is_enforce() {
        return finish(ctx, component, DISABLED).await;
    }
    use crate::services::chat::outbound::ports::IdleClear;
    let channel = pending.target_channel_id.get();
    let warn = |why| finish(ctx, component, why);
    finish(ctx, component, "실행할 컴퓨터를 변경하고 있어요…").await?;
    let home = (selected != NODE_PICKER_RESET_VALUE).then_some(selected.as_str());
    let Some(target) = home.map(str::to_owned).or_else(|| default_home(channel)) else {
        return warn("이 채널의 기본 컴퓨터를 확인할 수 없어요.").await;
    };
    let Ok(nodes) = list_online_node_choices(&data.shared, &data.provider).await else {
        return warn("컴퓨터 목록을 읽지 못했어요.").await;
    };
    let Some(node) = nodes.iter().find(|node| node.instance_id == target) else {
        return warn("이 AI를 실행할 수 있는 다른 컴퓨터를 골라 주세요.").await;
    };
    if let Some(reason) = node_selection_rejection(node, &data.provider, channel) {
        return warn(reason).await;
    }
    let mut cleared = false;
    let io = turn_io(&provider_http(&data.shared.http, ctx));
    let runtime = IdleClear(&io, &data.shared);
    let mut cancelled = String::new();
    let label = |input: &MoveInput| {
        let place = if input.channel == channel {
            "채널"
        } else {
            "스레드"
        };
        let guild = component
            .guild_id
            .map_or_else(|| "@me".into(), |id| id.to_string());
        format!(
            "[{place}의 {}번째 글](<https://discord.com/channels/{guild}/{}/{}>)",
            input.position, input.channel, input.message
        )
    };
    let result = async {
        if let Some((_, input)) = &confirmation {
            movement::cancel(runtime, &pending, input).await?;
            cancelled = format!("{}을 취소했어요. ", label(input));
        }
        movement::apply(runtime, &pending, home, node.direct, &mut cleared).await
    }
    .await;
    let content = match result {
        Ok(outcome) => format!("{} · {}", node.name(), home_write_note(&outcome)),
        Err(error) => {
            tracing::warn!(channel_id = %pending.target_channel_id, %error, "node selection refused");
            let at = error.downcast_ref::<IdleBlock>();
            if let Some(input) = at.and_then(|at| at.waiting.as_deref()) {
                pending.operation = Uuid::new_v4();
                let key = picker_id(pending.operation);
                let rows = vec![serenity::CreateActionRow::Buttons(vec![
                    serenity::CreateButton::new(format!("{key}:cancel"))
                        .label("취소하고 옮기기")
                        .style(serenity::ButtonStyle::Danger),
                    serenity::CreateButton::new(format!("{key}:keep"))
                        .label("그대로 두기")
                        .style(serenity::ButtonStyle::Secondary),
                ])];
                let mut text = format!(
                    "글 {}개가 대기 중이에요. ‘취소하고 옮기기’를 누르면 {}은 보내지 않아요.",
                    input.count,
                    label(input)
                );
                if !cancelled.is_empty() {
                    text.push_str(&format!(
                        "\n{cancelled}다른 대기 글 때문에 옮기지 못했어요."
                    ));
                } else if confirmation.is_some() {
                    text.push_str("\n대기 글이 바뀌어 취소하지 않았어요. 다시 확인해 주세요.");
                }
                NODE_PICKER_PENDING.insert(message_id, (pending, Some((selected, input.clone()))));
                return edit_card(ctx, component, &text, rows).await;
            }
            if at.is_some_and(|at| at.reason == "cancel_record")
                && let Some((_, input)) = &confirmation
            {
                cancelled = format!("{}을 취소했어요. ", label(input));
            }
            if at.is_some_and(|at| at.reason == "login_required") {
                let name = data.provider.display_name();
                let text = format!(
                    "{cancelled}선택한 컴퓨터에서 {name}에 로그인하지 않았어요. 로그인한 뒤 다시 골라 주세요."
                );
                return finish(ctx, component, &text).await;
            }
            let message = match at.map(|at| at.reason.as_str()) {
                Some("v2_queue" | "answering")
                    if confirmation.is_some() && cancelled.is_empty() =>
                {
                    movement::message("changed")
                }
                Some(reason) => movement::message(reason),
                None => UNCLEAR,
            };
            let notice = "일부 대화가 종료됐을 수 있어요. ";
            let prefix = if cleared { notice } else { "" };
            let thread = at
                .filter(|at| at.channel != channel)
                .map_or_else(String::new, |at| format!("<#{}> ", at.channel));
            let reason = at
                .filter(|_| message == UNCLEAR)
                .map_or(String::new(), |at| format!(" ({})", at.reason));
            format!("{prefix}{thread}{message}{reason}")
        }
    };
    if confirmation.is_some() && cancelled.is_empty() {
        pending.operation = Uuid::new_v4();
        let rows = build_node_picker_components(&nodes, pending.operation, home);
        NODE_PICKER_PENDING.insert(message_id, (pending, None));
        return edit_card(ctx, component, &content, rows).await;
    }
    finish(ctx, component, &format!("{cancelled}{content}")).await
}

async fn finish(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    text: &str,
) -> Result<(), Error> {
    edit_card(ctx, component, text, vec![]).await
}

async fn edit_card(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    text: &str,
    rows: Vec<serenity::CreateActionRow>,
) -> Result<(), Error> {
    if component.message.content.is_empty() {
        let mut parts = vec![json!({"type":10,"content":text})];
        parts.extend(rows.iter().map(|row| json!(row)));
        let card = DiscordMessage::container(parts, json!({"parse":[]}));
        if ctx
            .http
            .edit_original_interaction_response(&component.token, &card, vec![])
            .await
            .is_err()
        {
            return private_followup(ctx, component, text).await;
        }
    } else {
        component
            .edit_response(ctx, text_reply::edit().content(text).components(rows))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "node/tests"]
mod tests {
    use super::*;

    #[test]
    fn standalone_computer_has_a_name_without_a_worker_row() {
        crate::services::platform::shell::with_hostname_for_test("desk.local", || {
            assert_eq!(choice::computer_name("single-node", Some(&[])), "desk");
            assert_eq!(
                choice::computer_name("missing-worker", Some(&[])),
                "이름 확인 불가"
            );
        });
    }

    #[test]
    fn node_choice_checks_current_status_and_endpoint_before_write() {
        let _hosts =
            crate::config::session_hosts::force_for_test(Some("node-a"), &[(723399, "node-a")]);
        let mut node = node_choice_from_json(&serde_json::json!({
            "instance_id": "node-a", "status": "offline", "session_api_routable": true,
        }))
        .unwrap();
        let blocked = node_choice_from_json(&serde_json::json!({
            "instance_id": "node-a", "status": "offline", "capabilities": {"startup_failure":"schema_ahead"},
        }))
        .unwrap();
        let option = serde_json::to_value(node_option(&blocked, None)).unwrap();
        assert_eq!(option["description"], "옛 판이라 붙지 못함");
        assert_eq!(
            node_selection_rejection(&blocked, &ProviderKind::Claude, 723399),
            option["description"].as_str()
        );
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
}

#[cfg(test)]
#[path = "node_snapshot_tests.rs"]
mod snapshot_tests;
