use std::sync::Arc;
use std::time::Instant;

use uuid::Uuid;

use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
use crate::domain::ids::{ChannelId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::inherited_settings_parent;
use crate::services::cluster::intake_router_hook::{
    EffectiveIntakeRoutingConfig, owner_record::OwnerIdentity,
};
use crate::services::cluster::node_registry::node_supports_intake_provider;
use crate::services::discord::SharedData;

pub(super) const NODE_PICKER_MAX_OPTIONS: usize = 25;

#[derive(Clone)]
pub(super) struct NodePickerPending {
    pub(super) owner: UserId,
    pub(super) target_channel_id: ChannelId,
    pub(super) updated_at: Instant,
    pub(super) revision: i64,
    pub(super) operation: Uuid,
    pub(super) provider: String,
}

#[derive(Clone, Debug)]
pub(super) struct NodeChoice {
    pub(super) instance_id: String,
    pub(super) hostname: Option<String>,
    pub(super) status: String,
    pub(super) session_api_routable: bool,
    pub(super) labels: Vec<String>,
    pub(super) direct: bool,
}

pub(super) fn intake_routing_unavailable_message(
    effective: &EffectiveIntakeRoutingConfig,
) -> String {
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
    channel_id: ChannelId,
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

#[derive(Debug, thiserror::Error)]
#[error("{reason} (channel {channel})")]
pub(super) struct Blocked {
    pub(super) channel: u64,
    pub(super) reason: &'static str,
}

pub(super) const STREAM_REQUIRED: &str = "Windows에서는 화면 모드를 실행할 수 없어요. /tuimode에서 공식 통신 방식을 선택한 뒤 다시 시도해 주세요.";
pub(super) const UNCLEAR: &str = "현재 컴퓨터에서 대화를 안전하게 종료할 수 있는지 확인하지 못했어요. 연결과 대기 중인 글을 확인한 뒤 다시 시도해 주세요.";

pub(super) fn home_write_note(outcome: &WriteOutcome) -> &'static str {
    match outcome {
        WriteOutcome::Applied(_) | WriteOutcome::Reused(_) => "저장했습니다",
        WriteOutcome::Conflict(_) => {
            "저장 여부 미확정입니다. `/node`로 현재 설정을 다시 확인하세요"
        }
    }
}

pub(super) fn node_choice_from_json(node: &serde_json::Value) -> Option<NodeChoice> {
    let instance_id = node["instance_id"].as_str()?.trim();
    if instance_id.is_empty() || instance_id.len() > 100 {
        return None;
    }
    Some(NodeChoice {
        instance_id: instance_id.to_owned(),
        hostname: node["hostname"].as_str().map(str::to_owned),
        status: node["status"].as_str().unwrap_or("unknown").to_owned(),
        session_api_routable: node["session_api_routable"].as_bool() == Some(true),
        direct: crate::services::cluster::intake_worker_capabilities::direct_relay(node),
        labels: node["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|label| label.as_str().map(str::to_owned))
            .collect(),
    })
}

pub(super) async fn list_online_node_choices(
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

pub(super) fn default_home(channel: u64) -> Option<String> {
    crate::services::tui_o::cutover::with_boot_channels(|boot| boot?.configured_home(channel))
        .map(|(_, home, _)| home)
        .or_else(crate::config::session_hosts::local_node)
}

pub(super) fn node_selection_rejection(
    node: &NodeChoice,
    provider: &ProviderKind,
    channel: u64,
) -> Option<&'static str> {
    use crate::services::session_host::thread_host::{PolicyHost, configured_policy};
    use crate::services::tui_o::cutover::intake_route::configured_home;
    if node.status != "online" || !node.session_api_routable {
        return Some("선택한 노드가 꺼져 있거나 세션 API 접속점이 없습니다.");
    }
    let home = configured_home(provider.as_str(), channel);
    if node.direct {
        return (!crate::services::session_host::surface_policy::uses_relay(provider, channel))
            .then_some(STREAM_REQUIRED);
    }
    if match configured_policy(channel) {
        PolicyHost::Hosted {
            endpoint,
            via_parent,
        } => {
            via_parent.is_some()
                || endpoint.execution_node != node.instance_id
                    && (home.is_none() || endpoint.on_node(&node.instance_id).is_none())
        }
        PolicyHost::Unknown(_) => true,
        PolicyHost::Unconfigured => {
            home.is_some() && default_home(channel).as_ref() != Some(&node.instance_id)
        }
    } {
        return Some(
            "선택한 컴퓨터에 이 채널과 같은 종류의 세션 호스트가 하나로 지정돼 있지 않아요. 다른 컴퓨터를 선택해 주세요.",
        );
    }
    None
}
