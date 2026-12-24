use std::future::ready;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;

use crate::eventbus::{BroadcastTx, DASHBOARD_RESYNC, ResyncReason, emit_event};
use crate::services::discord::pg_wakeup::{DashboardNotice, subscribe_dashboard};

#[derive(Deserialize, Serialize)]
struct Changed {
    topic: String,
    id: String,
    project_id: Option<String>,
    op: String,
    revision: Option<i64>,
    hint: Option<Hint>,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum Hint {
    ProjectItem { board_stage: String },
    Agent { working: bool },
}

pub(super) fn spawn(pool: &PgPool, events: BroadcastTx) {
    let relay = subscribe_dashboard(pool).for_each(move |notice| {
        match notice {
            DashboardNotice::Changed(payload) => match serde_json::from_str::<Changed>(&payload) {
                Ok(changed) => emit_event(&events, "dashboard_changed", json!(changed)),
                Err(error) => tracing::warn!(%error, "dashboard change notice is unreadable"),
            },
            DashboardNotice::Missed => {
                let reason = ResyncReason::ListenerReconnected;
                emit_event(&events, DASHBOARD_RESYNC, json!({ "reason": reason }));
            }
        }
        ready(())
    });
    tokio::spawn(relay);
}
