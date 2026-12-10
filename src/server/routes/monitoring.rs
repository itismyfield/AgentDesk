use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use poise::serenity_prelude::ChannelId;
use serde::Deserialize;
use serde_json::json;

use super::AppState;
use super::respond::{Reply, ok};
use crate::services::monitoring_store::global_monitoring_store;

// Category: ops

#[derive(Debug, Deserialize)]
pub(crate) struct UpsertMonitoringBody {
    key: String,
    description: String,
}

pub async fn upsert_monitoring(
    State(state): State<AppState>,
    Path(channel_id): Path<u64>,
    Json(body): Json<UpsertMonitoringBody>,
) -> Reply {
    let key = body.key.trim();
    let description = body.description.trim();
    if key.is_empty() || description.is_empty() {
        let field = if key.is_empty() { "key" } else { "description" };
        let error = format!("{field} is required");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"status": "error", "error": error})),
        );
    }

    let active_count = {
        let monitoring = global_monitoring_store();
        let mut store = monitoring.lock().await;
        store.upsert(channel_id, key.to_string(), description.to_string())
    };
    schedule_render(&state, channel_id);

    ok(json!({"status": "ok", "active_count": active_count}))
}

pub async fn remove_monitoring(
    State(state): State<AppState>,
    Path((channel_id, key)): Path<(u64, String)>,
) -> Reply {
    let active_count = {
        let monitoring = global_monitoring_store();
        let mut store = monitoring.lock().await;
        store.remove(channel_id, &key)
    };
    schedule_render(&state, channel_id);

    ok(json!({"status": "ok", "active_count": active_count}))
}

pub async fn list_monitoring(State(_state): State<AppState>, Path(channel_id): Path<u64>) -> Reply {
    let entries = {
        let monitoring = global_monitoring_store();
        let store = monitoring.lock().await;
        store.list(channel_id)
    };

    ok(json!({"status": "ok", "active_count": entries.len(), "entries": entries}))
}

fn schedule_render(state: &AppState, channel_id: u64) {
    crate::services::discord::monitoring_status::schedule_render_channel(
        global_monitoring_store(),
        state.health_registry.clone(),
        ChannelId::new(channel_id),
    );
}
