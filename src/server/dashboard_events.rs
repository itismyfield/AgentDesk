use std::future::ready;
use std::sync::Arc;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;

use crate::eventbus::{BroadcastTx, DASHBOARD_RESYNC, ResyncReason, emit_event};
use crate::server::dashboard_reads::DashboardReads;
use crate::services::chat::pg_wakeup::{DashboardNotice, dashboard_listening, subscribe_dashboard};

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
    ProjectItem {
        board_stage: String,
    },
    Agent {
        working: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
    },
    Turn {
        agent_id: Option<String>,
        channel_id: Option<String>,
        running: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<Tool>,
    },
}

#[derive(Deserialize, Serialize)]
struct Session {
    key: String,
    active: bool,
}

#[derive(Deserialize, Serialize)]
struct Tool {
    name: Option<String>,
    started_at: Option<String>,
}

pub(super) fn spawn(pool: &PgPool, events: BroadcastTx) -> Arc<DashboardReads> {
    let notices = subscribe_dashboard(pool);
    let reads = DashboardReads::new(dashboard_listening(pool));
    let relayed = Arc::clone(&reads);
    let relay = notices.for_each(move |notice| {
        match notice {
            DashboardNotice::Changed(payload) => match serde_json::from_str::<Changed>(&payload) {
                Ok(changed) => {
                    if changed.topic == "decision" {
                        crate::services::chat::decisions::runtime::wake();
                    }
                    relayed.changed(&changed.topic);
                    emit_event(&events, "dashboard_changed", json!(changed));
                }
                Err(error) => {
                    relayed.all_changed();
                    tracing::warn!(%error, "dashboard change notice is unreadable");
                }
            },
            DashboardNotice::Missed => {
                relayed.all_changed();
                let reason = ResyncReason::ListenerReconnected;
                emit_event(&events, DASHBOARD_RESYNC, json!({ "reason": reason }));
            }
        }
        ready(())
    });
    tokio::spawn(relay);
    reads
}
