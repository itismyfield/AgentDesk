use super::super::respond::error;
use super::{AppState, RecallBody, Reply, StatusCode, Value, json, ok, trimmed_nonempty};
use crate::domain::ids::ChannelId;
use crate::services::channel_roles::{SettingsChannel, resolve_role_binding, resolve_workspace};
use crate::services::memory::{
    MementoBackend, MementoRuntimeConfig, memento::session_workspace, resolve_memento_agent_id,
};
use crate::utils::redact::redact_known_secrets;
use std::time::Duration;

pub(super) async fn run(state: &AppState, body: RecallBody) -> Reply {
    let Some(agent) = trimmed_nonempty(body.agent_id.as_deref()) else {
        return error(StatusCode::BAD_REQUEST, "agent_id is required");
    };
    let request = async {
        let pool = state.pg_pool_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let channel = crate::db::agents::load_agent_channel_bindings_pg(pool, agent)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .and_then(|binding| binding.primary_channel())
            .and_then(|raw| crate::config::channel_snowflake(&raw))
            .map(ChannelId::new)
            .ok_or(StatusCode::NOT_FOUND)?;
        let settings = SettingsChannel::of(channel, None);
        let role = resolve_role_binding(&settings)
            .filter(|role| role.role_id == agent)
            .ok_or(StatusCode::NOT_FOUND)?;
        let (source, name) = settings.key();
        let path = resolve_workspace(source, name);
        let config = MementoRuntimeConfig::load().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let workspace = session_workspace(
            &config,
            &role.memory,
            path.as_deref(),
            &role.role_id,
            source.get(),
        )
        .await;
        let agent_id = resolve_memento_agent_id(&role.role_id, source.get());
        let limit = body.limit.unwrap_or(20).clamp(1, 200);
        let mut args =
            json!({"workspace":workspace,"agentId":agent_id,"pageSize":limit,"excludeSeen":false});
        let keywords: Vec<_> = body
            .keywords
            .iter()
            .flatten()
            .filter_map(|k| trimmed_nonempty(Some(k)))
            .collect();
        if !keywords.is_empty() {
            args["keywords"] = json!(keywords);
        }
        if let Some(text) = trimmed_nonempty(body.text.as_deref()) {
            args["text"] = json!(text);
        }
        let result = MementoBackend::new(role.memory)
            .call_tool(&config, "recall", args)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let rows = result.payload["fragments"]
            .as_array()
            .ok_or(StatusCode::BAD_GATEWAY)?;
        rows.iter()
            .take(limit as usize)
            .map(fragment)
            .collect::<Result<Vec<_>, _>>()
    };
    match tokio::time::timeout(Duration::from_secs(3), request).await {
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "memento recall timed out"),
        Ok(Err(status)) => error(status, "memento recall unavailable"),
        Ok(Ok(fragments)) => {
            ok(json!({"source":"memento","detected_backend":"memento","fragments":fragments}))
        }
    }
}

fn fragment(row: &Value) -> Result<Value, StatusCode> {
    let text = |key: &str| row[key].as_str().map(redact_known_secrets);
    let content = text("content").ok_or(StatusCode::BAD_GATEWAY)?;
    let keywords: Vec<_> = row["keywords"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(redact_known_secrets)
        .collect();
    Ok(json!({
        "id":text("id").unwrap_or_default(),
        "content":content,
        "topic":text("topic").unwrap_or_default(),
        "type":text("type").unwrap_or_default(),
        "importance":row["importance"].as_f64(),
        "workspace":text("workspace"),
        "keywords":keywords,
        "created_at":text("createdAt").or_else(||text("created_at")),
    }))
}
