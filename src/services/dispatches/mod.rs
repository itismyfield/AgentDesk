use serde_json::{Value, json};

use crate::config::ClusterDispatchRoutingConfig;

// #1693: Discord delivery transport / error types / delivery-guard helper
// migrated from `crate::services::discord_delivery` (the flat path is kept
// as a re-export in `services/mod.rs` for compatibility).
pub mod cluster_hooks;
pub mod command_bot_launch;
pub mod discord_delivery;
pub mod http_outbound;
pub(crate) mod notify_recovery;
pub mod thread_reuse;

// #1730: Claim-owner capability matching and routing diagnostics semantics
// live in the service layer; DB modules only select/mark/persist.
pub(crate) mod outbox_claiming;

// #1694: Dispatch outbox queue worker + state-transition logic, extracted
// from `src/server/routes/dispatches/outbox.rs`. See module doc for the
// route ↔ service ↔ db boundary.
pub mod outbox_queue;
pub mod outbox_route;
pub(crate) mod result_header;
pub mod routing_constraint;
pub mod thread_archive_defer;
pub mod wait_queue;

// #3037: dispatch loopback request DTO (`UpdateDispatchBody`) relocated here
// from `crate::server::routes::dispatches::crud` so the dependency direction is
// server → services. Re-exported below for the existing call sites.
pub mod dtos;
pub use dtos::UpdateDispatchBody;

fn cluster_default_required_capabilities(routing: &ClusterDispatchRoutingConfig) -> Option<Value> {
    if routing.default_preferred_labels.is_empty() {
        None
    } else {
        Some(json!({
            "preferred": { "labels": routing.default_preferred_labels }
        }))
    }
}

fn effective_required_capabilities(
    dispatch_required: Option<&Value>,
    cluster_default: Option<&Value>,
) -> (Option<Value>, &'static str) {
    match dispatch_required {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) if map.is_empty() => {}
        Some(required) => return (Some(required.clone()), "dispatch"),
    }
    match cluster_default {
        Some(required) => (Some(required.clone()), "cluster_default"),
        None => (None, "none"),
    }
}

/// Bumps the in-batch active count of the first worker node matching `instance_id`,
/// so claim and wait-queue batches apply the same per-node capacity accounting.
fn increment_active_dispatch_count(worker_nodes: &mut [Value], instance_id: &str) {
    let Some(node) = worker_nodes
        .iter_mut()
        .find(|node| node.get("instance_id").and_then(Value::as_str) == Some(instance_id))
    else {
        return;
    };
    let active = node
        .get("active_dispatch_count")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(1);
    if let Some(object) = node.as_object_mut() {
        object.insert("active_dispatch_count".to_string(), json!(active));
    }
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct LinkDispatchThreadBody {
    pub dispatch_id: String,
    pub thread_id: String,
    pub channel_id: Option<String>,
}
