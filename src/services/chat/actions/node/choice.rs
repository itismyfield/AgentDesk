use std::sync::Arc;
use std::time::Instant;

use uuid::Uuid;

use crate::db::channel_home_preferences::{self as homes, WriteOutcome};
use crate::domain::ids::{ChannelId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::inherited_settings_parent;
use crate::services::chat::SharedData;
use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
use crate::services::cluster::node_registry::node_supports_intake_provider;

pub const NODE_PICKER_MAX_OPTIONS: usize = 25;

#[derive(Clone)]
pub struct NodePickerPending {
    pub owner: UserId,
    pub target_channel_id: ChannelId,
    pub updated_at: Instant,
    pub revision: i64,
    pub operation: Uuid,
    pub provider: String,
}

#[derive(Clone, Debug)]
pub struct NodeChoice {
    pub instance_id: String,
    pub hostname: Option<String>,
    pub status: String,
    pub offline_reason: Option<&'static str>,
    pub session_api_routable: bool,
    pub direct: bool,
}

pub const DISABLED: &str = "컴퓨터 선택 기능이 꺼져 있어요.";

fn hostname(name: Option<&str>, nodes: &[serde_json::Value]) -> String {
    let Some(host) = name.map(str::trim).filter(|s| !s.is_empty()) else {
        return "이름 확인 불가".into();
    };
    let host = host.trim_end_matches(".local");
    let family = |s: &str| {
        let name = s.to_ascii_lowercase();
        if name.contains("macbook") {
            Some("맥북")
        } else if name.contains("mac-mini") || name.contains("macmini") {
            Some("맥 미니")
        } else {
            None
        }
    };
    let label = family(host);
    if let Some(label) = label
        && !nodes
            .iter()
            .filter_map(|n| n["hostname"].as_str())
            .any(|n| n.trim_end_matches(".local") != host && family(n) == Some(label))
    {
        return label.into();
    }
    host.to_owned()
}

pub fn computer_name(id: &str, nodes: Option<&[serde_json::Value]>) -> String {
    match id {
        "실행 중인 세션 없음" => "없음".into(),
        "확인 불가" => id.into(),
        _ => {
            let Some(nodes) = nodes else {
                return "확인 불가".into();
            };
            let node = nodes.iter().find(|n| n["instance_id"] == id);
            use crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
            if node.is_none()
                && (id == "single-node" || id == resolve_self_instance_id_without_config())
            {
                let local = crate::services::platform::hostname_short();
                return hostname(Some(&local), nodes);
            }
            hostname(node.and_then(|n| n["hostname"].as_str()), nodes)
        }
    }
}

impl NodeChoice {
    pub fn name(&self) -> String {
        self.hostname
            .clone()
            .unwrap_or_else(|| "이름 확인 불가".into())
    }
}

pub async fn channel_node_override(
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

pub const STREAM_REQUIRED: &str = "Windows에서는 화면 모드를 실행할 수 없어요. /tuimode에서 공식 통신 방식을 선택한 뒤 다시 시도해 주세요.";
pub const UNCLEAR: &str = "현재 컴퓨터에서 대화를 안전하게 종료할 수 있는지 확인하지 못했어요. 연결과 대기 중인 글을 확인한 뒤 다시 시도해 주세요.";

pub fn home_write_note(outcome: &WriteOutcome) -> &'static str {
    match outcome {
        WriteOutcome::Applied(_) | WriteOutcome::Reused(_) => "저장했습니다",
        WriteOutcome::Conflict(_) => {
            "저장 여부 미확정입니다. `/node`로 현재 설정을 다시 확인하세요"
        }
    }
}

pub fn node_choice_from_json(node: &serde_json::Value) -> Option<NodeChoice> {
    let instance_id = node["instance_id"].as_str()?.trim();
    if instance_id.is_empty() || instance_id.len() > 100 {
        return None;
    }
    Some(NodeChoice {
        instance_id: instance_id.to_owned(),
        hostname: node["hostname"].as_str().map(str::to_owned),
        status: node["status"].as_str().unwrap_or("unknown").to_owned(),
        offline_reason: (node["status"] == "offline"
            && node["capabilities"]["startup_failure"] == "schema_ahead")
            .then_some("옛 판이라 붙지 못함"),
        session_api_routable: node["session_api_routable"].as_bool() == Some(true),
        direct: crate::services::cluster::intake_worker_capabilities::direct_relay(node),
    })
}

pub async fn list_online_node_choices(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> Result<Vec<NodeChoice>, String> {
    Ok(choices(
        &registry_nodes(shared.pg_pool.as_ref()).await?,
        provider,
    ))
}

pub async fn registry_nodes(pool: Option<&sqlx::PgPool>) -> Result<Vec<serde_json::Value>, String> {
    let pool = pool.ok_or("컴퓨터 목록을 읽지 못했어요.")?;
    let ttl = crate::config::runtime_config()
        .cluster
        .lease_ttl_secs
        .max(1);
    crate::services::cluster::node_registry::list_worker_nodes(pool, ttl).await
}

pub fn choices(nodes: &[serde_json::Value], provider: &ProviderKind) -> Vec<NodeChoice> {
    let mut choices: Vec<_> = nodes
        .iter()
        .filter(|node| node_supports_intake_provider(node, provider.as_str()))
        .filter_map(node_choice_from_json)
        .map(|mut node| {
            node.hostname = Some(hostname(node.hostname.as_deref(), nodes));
            node
        })
        .collect();
    choices.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
    choices
}

pub fn default_home(channel: u64) -> Option<String> {
    crate::services::tui_o::cutover::with_boot_channels(|boot| boot?.configured_home(channel))
        .map(|(_, home, _)| home)
        .or_else(crate::config::session_hosts::local_node)
}

pub fn node_selection_rejection(
    node: &NodeChoice,
    provider: &ProviderKind,
    channel: u64,
) -> Option<&'static str> {
    use crate::services::session_host::thread_host::{PolicyHost, configured_policy};
    use crate::services::tui_o::cutover::intake_route::configured_home;
    if node.status != "online" || !node.session_api_routable {
        return Some(
            node.offline_reason
                .unwrap_or("선택한 컴퓨터가 꺼져 있거나 세션에 연결할 수 없어요."),
        );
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
