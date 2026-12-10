use std::collections::{BTreeMap, BTreeSet};
use std::sync::{LazyLock, RwLock};

use serde_json::{Value, json};
use sqlx::PgPool;

static ACTIVE_INTAKE_WORKER_PROVIDERS: LazyLock<RwLock<BTreeSet<String>>> =
    LazyLock::new(|| RwLock::new(BTreeSet::new()));

const PRESERVE_ON_CANCEL_V1: &str = "preserve_on_cancel_v1";
const SCHEDULED_MESSAGE_DISCORD_MENTION_CONSUMER_V1: &str = "discord_mention_consumer_v1";

/// Providers whose resident owner control loop runs here, and whose owner REST credentials are loaded.
static ROUTING_OWNER: LazyLock<RwLock<[BTreeSet<String>; 2]>> =
    LazyLock::new(|| RwLock::new([BTreeSet::new(), BTreeSet::new()]));

/// Only this runtime publishes its own capability; a gateway never fills it for another node.
pub fn publish_routing_owner(provider: &str, rest_ready: bool) {
    let provider = provider.trim().to_ascii_lowercase();
    let mut owner = ROUTING_OWNER.write().unwrap_or_else(|e| e.into_inner());
    owner[0].insert(provider.clone());
    if rest_ready {
        owner[1].insert(provider);
    } else {
        owner[1].remove(&provider);
    }
}

/// Verified source of the running executable, published once by the parent at server start.
static RUNNING_BUILD: RwLock<Option<(String, String)>> = RwLock::new(None);
const RUNNING_BUILD_KEY: &str = "running_build";

pub fn publish_running_build(source_sha: &str, target: &str) {
    *RUNNING_BUILD.write().unwrap_or_else(|e| e.into_inner()) =
        Some((source_sha.to_owned(), target.to_owned()));
}

/// Capabilities for the registration upsert: the build and boot travel with that row's pid and
/// start time, so a capability refresh never pairs a new build with the previous boot.
pub fn registration_capabilities(capabilities: &Value) -> Value {
    let mut capabilities = capabilities.clone();
    let build = RUNNING_BUILD
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let boot = crate::services::process_boot::initialize();
    if let Some(object) = capabilities.as_object_mut() {
        object.insert(
            RUNNING_BUILD_KEY.to_string(),
            json!({
                "source_sha": build.as_ref().map(|(sha, _)| sha),
                "target": build.as_ref().map(|(_, target)| target),
                "boot_id": boot.id,
                "boot_started_at_ms": boot.started_at_ms,
            }),
        );
    }
    capabilities
}

// Count live gateway owners so one bot stopping does not hide another bot's intent.
static GATEWAY_WAITER_PROVIDERS: LazyLock<RwLock<BTreeMap<String, usize>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

static GATEWAY_CANDIDATES: RwLock<BTreeMap<String, BTreeMap<String, usize>>> =
    RwLock::new(BTreeMap::new());

/// Advertise a gateway candidate while its startup, serving, or retry task lives.
pub struct GatewayCandidate {
    provider: String,
    token_hash: String,
}

impl GatewayCandidate {
    pub fn register(provider: &str, token_hash: &str) -> Self {
        let mut candidates = GATEWAY_CANDIDATES
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *candidates
            .entry(provider.to_owned())
            .or_default()
            .entry(token_hash.to_owned())
            .or_default() += 1;
        Self {
            provider: provider.to_owned(),
            token_hash: token_hash.to_owned(),
        }
    }
}

impl Drop for GatewayCandidate {
    fn drop(&mut self) {
        let mut candidates = GATEWAY_CANDIDATES
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(tokens) = candidates.get_mut(&self.provider) {
            if let Some(count) = tokens.get_mut(&self.token_hash) {
                *count -= 1;
                if *count == 0 {
                    tokens.remove(&self.token_hash);
                }
            }
            if tokens.is_empty() {
                candidates.remove(&self.provider);
            }
        }
    }
}

pub fn register_intake_worker_provider(provider: &str) {
    let provider = provider.trim().to_ascii_lowercase();
    if provider.is_empty() {
        return;
    }
    if let Ok(mut providers) = ACTIVE_INTAKE_WORKER_PROVIDERS.write() {
        providers.insert(provider);
    }
}

pub(super) fn active_intake_worker_providers() -> Vec<String> {
    ACTIVE_INTAKE_WORKER_PROVIDERS
        .read()
        .map(|providers| providers.iter().cloned().collect())
        .unwrap_or_default()
}

/// Keeps gateway intent advertised until cancellation or backend ownership ends.
pub struct GatewayWaiterGuard {
    state: std::sync::Arc<GatewayWaiterState>,
}

struct GatewayWaiterState {
    provider: String,
    advertised: std::sync::atomic::AtomicBool,
}

pub struct GatewayWaiterCancellation(std::sync::Weak<GatewayWaiterState>);

impl GatewayWaiterCancellation {
    pub fn withdraw(self) {
        if let Some(state) = self.0.upgrade() {
            state.withdraw();
        }
    }
}

impl GatewayWaiterGuard {
    pub fn new(provider: &str) -> Self {
        let provider = provider.trim().to_ascii_lowercase();
        if !provider.is_empty() {
            let mut providers = GATEWAY_WAITER_PROVIDERS
                .write()
                .unwrap_or_else(|error| error.into_inner());
            *providers.entry(provider.clone()).or_default() += 1;
        }
        Self {
            state: std::sync::Arc::new(GatewayWaiterState {
                provider,
                advertised: std::sync::atomic::AtomicBool::new(true),
            }),
        }
    }

    pub fn cancellation(&self) -> GatewayWaiterCancellation {
        GatewayWaiterCancellation(std::sync::Arc::downgrade(&self.state))
    }
}

impl Drop for GatewayWaiterGuard {
    fn drop(&mut self) {
        self.state.withdraw();
    }
}

impl GatewayWaiterState {
    fn withdraw(&self) {
        let mut providers = GATEWAY_WAITER_PROVIDERS
            .write()
            .unwrap_or_else(|error| error.into_inner());
        // Rollback and backend exit release this owner's reference exactly once.
        if !self
            .advertised
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        if let Some(count) = providers.get_mut(&self.provider) {
            *count -= 1;
            if *count == 0 {
                providers.remove(&self.provider);
            }
        }
    }
}

fn active_gateway_waiter_providers() -> Vec<String> {
    GATEWAY_WAITER_PROVIDERS
        .read()
        .map(|providers| providers.keys().cloned().collect())
        .unwrap_or_default()
}

/// Is `node` currently waiting for (or holding) the gateway for `provider`?
///
/// A node that does not advertise this must never be yielded to: it is not
/// contending for the lease, so handing the gateway over would leave Discord
/// unserved.
pub fn node_awaits_gateway(node: &Value, provider: &str) -> bool {
    let provider = provider.trim().to_ascii_lowercase();
    if provider.is_empty() {
        return false;
    }
    node.get("capabilities")
        .and_then(|capabilities| capabilities.get("discord_gateway"))
        .and_then(|gateway| gateway.get("waiting_providers"))
        .and_then(Value::as_array)
        .map(|providers| {
            providers
                .iter()
                .filter_map(Value::as_str)
                .any(|candidate| candidate.trim().eq_ignore_ascii_case(&provider))
        })
        .unwrap_or(false)
}

pub fn capabilities_with_runtime_state(base: &Value) -> Value {
    let mut capabilities = base.as_object().cloned().unwrap_or_default();
    // Only the registration upsert writes this key; a copied config value must not stand in for it.
    capabilities.remove(RUNNING_BUILD_KEY);
    super::readiness::publish(&mut capabilities);
    let candidates = GATEWAY_CANDIDATES.read().unwrap_or_else(|e| e.into_inner());
    let token_hashes: BTreeMap<_, _> = candidates
        .iter()
        .map(|(provider, tokens)| (provider, tokens.keys().collect::<Vec<_>>()))
        .collect();
    capabilities.insert("discord_gateway_candidates".to_owned(), json!(token_hashes));
    drop(candidates);
    super::machine_resources::publish(&mut capabilities);
    super::execution_capacity::publish(&mut capabilities);
    let providers = active_intake_worker_providers();
    capabilities.insert(
        "intake_worker".to_string(),
        json!({
            "enabled": !providers.is_empty(),
            "providers": providers,
            "features": [PRESERVE_ON_CANCEL_V1, "execution_requirements_v1", super::attachment_transfer::CAPABILITY],
        }),
    );
    let owner = ROUTING_OWNER.read().unwrap_or_else(|e| e.into_inner());
    if !owner[0].is_empty() {
        capabilities.insert(
            "routing_owner".to_string(),
            json!({ "control": owner[0], "rest": owner[1] }),
        );
    }
    drop(owner);
    let gateway_waiters = active_gateway_waiter_providers();
    capabilities.insert(
        "discord_gateway".to_string(),
        json!({ "waiting_providers": gateway_waiters }),
    );
    let scheduled_messages = capabilities
        .entry("scheduled_messages".to_string())
        .or_insert_with(|| json!({}));
    if !scheduled_messages.is_object() {
        *scheduled_messages = json!({});
    }
    if let Some(features) = scheduled_messages.as_object_mut() {
        features.insert(
            SCHEDULED_MESSAGE_DISCORD_MENTION_CONSUMER_V1.to_string(),
            Value::Bool(true),
        );
    }
    if let Some(features) = scheduled_messages.as_object_mut() {
        features.insert("image_consumer_v1".to_string(), Value::Bool(true));
    }
    let outbox = capabilities
        .entry("message_outbox".to_string())
        .or_insert_with(|| json!({}));
    if !outbox.is_object() {
        *outbox = json!({});
    }
    if let Some(features) = outbox.as_object_mut() {
        features.insert("image_consumer_v1".to_string(), Value::Bool(true));
    }
    let [group, flag] = crate::services::pipeline_routes::STAGE_LOCK_CAPABILITY;
    let pipeline = capabilities
        .entry(group.to_string())
        .or_insert_with(|| json!({}));
    if !pipeline.is_object() {
        *pipeline = json!({});
    }
    if let Some(features) = pipeline.as_object_mut() {
        features.insert(flag.to_string(), Value::Bool(true));
    }
    Value::Object(capabilities)
}

pub fn node_supports_intake_provider(node: &Value, provider: &str) -> bool {
    node_intake_worker(node, provider).is_some()
}

/// Returns whether a worker can safely consume this request's protocol shape.
/// Legacy provider-capable workers remain eligible for non-preserving requests,
/// while preserving requests require an explicit versioned feature advertisement.
pub fn node_supports_intake_request(
    node: &Value,
    provider: &str,
    preserve_on_cancel: bool,
) -> bool {
    let Some(intake_worker) = node_intake_worker(node, provider) else {
        return false;
    };
    !preserve_on_cancel
        || intake_worker
            .get("features")
            .and_then(Value::as_array)
            .is_some_and(|features| {
                features
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|feature| feature.trim().eq_ignore_ascii_case(PRESERVE_ON_CANCEL_V1))
            })
}

fn node_intake_worker<'a>(node: &'a Value, provider: &str) -> Option<&'a Value> {
    let provider = provider.trim().to_ascii_lowercase();
    if provider.is_empty() {
        return None;
    }
    let intake_worker = node.get("capabilities")?.get("intake_worker")?;
    if intake_worker.get("enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    intake_worker
        .get("providers")
        .and_then(Value::as_array)
        .is_some_and(|providers| {
            providers
                .iter()
                .filter_map(Value::as_str)
                .any(|candidate| candidate.trim().eq_ignore_ascii_case(&provider))
        })
        .then_some(intake_worker)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(features: Option<Value>) -> Value {
        let mut intake_worker = serde_json::Map::from_iter([
            ("enabled".to_string(), Value::Bool(true)),
            ("providers".to_string(), json!(["claude"])),
        ]);
        if let Some(features) = features {
            intake_worker.insert("features".to_string(), features);
        }
        json!({ "capabilities": { "intake_worker": intake_worker } })
    }

    #[test]
    fn preserving_request_rejects_malformed_or_wrong_features() {
        assert!(!node_supports_intake_request(
            &node(Some(Value::String(PRESERVE_ON_CANCEL_V1.to_string()))),
            "claude",
            true
        ));
        assert!(!node_supports_intake_request(
            &node(Some(json!(["other_feature"]))),
            "claude",
            true
        ));
    }
}

pub async fn refresh_worker_node_runtime_capabilities(
    pool: &PgPool,
    instance_id: &str,
) -> Result<(), String> {
    let base = crate::config::snapshot()
        .map(|config| super::session_routing::node_capabilities(&config))
        .unwrap_or_else(|| {
            super::session_routing::node_capabilities(&crate::config::Config::default())
        });
    let capabilities = capabilities_with_runtime_state(&base);
    // A refresh can race registration. Leave the previous boot's gateway evidence
    // together until its replacement captures it in the registration upsert.
    sqlx::query(
        "UPDATE worker_nodes
            SET capabilities = ($2::jsonb - 'heartbeat_streak_since')
                || jsonb_strip_nulls(jsonb_build_object('heartbeat_streak_since',
                    worker_nodes.capabilities->'heartbeat_streak_since'))
                || CASE WHEN worker_nodes.capabilities ? 'running_build'
                    THEN jsonb_build_object('running_build', worker_nodes.capabilities->'running_build')
                    ELSE '{}'::jsonb END
                || CASE WHEN worker_nodes.capabilities ? 'discord_gateway_restart'
                    THEN jsonb_build_object('discord_gateway_restart', worker_nodes.capabilities->'discord_gateway_restart')
                    ELSE '{}'::jsonb END
                || CASE WHEN worker_nodes.capabilities #>> '{running_build,boot_id}' <> $3
                    THEN jsonb_build_object(
                        'execution_readiness', worker_nodes.capabilities->'execution_readiness',
                        'discord_gateway_candidates', worker_nodes.capabilities->'discord_gateway_candidates'
                    )
                    ELSE '{}'::jsonb END,
                updated_at = NOW()
          WHERE instance_id = $1",
    )
    .bind(instance_id)
    .bind(capabilities)
    .bind(&crate::services::process_boot::initialize().id)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| format!("refresh worker_node runtime capabilities: {error}"))
}
