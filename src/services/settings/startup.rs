use super::{
    KvSeedAction, RETIRED_CONFIG_KEY_PREFIXES, RETIRED_CONFIG_KEYS, config_default_seed_actions,
};
use crate::config::{ClusterRole, Config};
use crate::db::postgres::shared_config::{
    delete_kv_meta, delete_kv_meta_prefix, put_kv_meta_if_absent, shared_config_initialized,
    upsert_kv_meta,
};
use crate::db::postgres::{connect_for_startup, register_repo, sync_agents_from_config_pg};
use sqlx::PgPool;
use std::collections::BTreeSet;

pub(crate) async fn startup_reseed(pool: &PgPool, config: &Config) -> Result<(), String> {
    if !shared_config_sync_enabled(config) {
        if !shared_config_initialized(pool).await? {
            return Err(
                "shared configuration is not initialized; start a node configured as \
                 cluster.role=hub before starting runner/auto nodes (missing server_port \
                 or runtime-config); this node will not seed the shared database"
                    .to_string(),
            );
        }
        tracing::info!(
            role = %config.cluster.role,
            "[startup] using hub-owned shared configuration; skipping all local YAML reseeding"
        );
        return Ok(());
    }

    apply_kv_seed_actions(pool, &config_default_seed_actions(config)).await?;
    delete_kv_meta(pool, RETIRED_CONFIG_KEYS).await?;
    for prefix in RETIRED_CONFIG_KEY_PREFIXES {
        delete_kv_meta_prefix(pool, prefix).await?;
    }
    upsert_kv_meta(pool, "server_port", &config.server.port.to_string()).await?;
    super::seed_runtime_config_defaults_pg(pool, config).await?;

    for repo_id in normalized_repo_ids(&config.github.repos) {
        register_repo(pool, &repo_id).await?;
    }

    sync_agents_from_config_pg(pool, &config.agents).await?;
    Ok(())
}

pub async fn startup_reseed_with_warmup_pool(
    runtime_pool: &PgPool,
    config: &Config,
) -> Result<(), String> {
    if !shared_config_sync_enabled(config) {
        return startup_reseed(runtime_pool, config).await;
    }
    let startup_pg_pool = match connect_for_startup(config).await {
        Ok(pool) => pool,
        Err(error) => {
            tracing::warn!(
                "[startup] postgres warmup pool unavailable; falling back to runtime pool: {error}"
            );
            None
        }
    };
    let startup_pool = startup_pg_pool.as_ref().unwrap_or(runtime_pool);
    startup_reseed(startup_pool, config).await?;
    drop(startup_pg_pool);
    Ok(())
}

pub fn shared_config_sync_enabled(config: &Config) -> bool {
    !config.cluster.enabled || config.cluster.role == ClusterRole::Hub
}

async fn apply_kv_seed_actions(pool: &PgPool, actions: &[KvSeedAction]) -> Result<(), String> {
    for action in actions {
        match action {
            KvSeedAction::Put { key, value } => upsert_kv_meta(pool, key, value).await?,
            KvSeedAction::PutIfAbsent { key, value } => {
                put_kv_meta_if_absent(pool, key, value).await?;
            }
            KvSeedAction::Delete { key } => delete_kv_meta(pool, &[key]).await?,
        }
    }
    Ok(())
}

fn normalized_repo_ids(repo_ids: &[String]) -> Vec<String> {
    let mut deduped = BTreeSet::new();
    for raw_repo_id in repo_ids {
        let repo_id = raw_repo_id.trim();
        if repo_id.is_empty() {
            continue;
        }
        if !repo_id.contains('/') {
            tracing::warn!(
                "[startup] skipping invalid github.repos entry {:?}: expected owner/repo",
                raw_repo_id
            );
            continue;
        }
        deduped.insert(repo_id.to_string());
    }
    deduped.into_iter().collect()
}

#[cfg(test)]
#[path = "startup_tests.rs"]
mod tests;

use crate::config::session_hosts::{
    ChannelEndpoint,
    migration::{MigrationRow, RowSource},
};
use crate::db::dispatched_sessions::hosted_execution::HostedRecord;

pub struct PgRows<'a>(pub Option<&'a PgPool>);
impl RowSource for PgRows<'_> {
    fn available(&self) -> bool {
        self.0.is_some()
    }
    async fn rows(
        &self,
        channels: &BTreeSet<u64>,
        moved: &[ChannelEndpoint],
    ) -> Result<Vec<MigrationRow>, String> {
        use sqlx::Row;
        let pool = self.0.ok_or("postgres pool unavailable")?;
        let ids: Vec<String> = channels.iter().map(u64::to_string).collect();
        let hosts: Vec<_> = moved.iter().map(|core| core.host.as_str()).collect();
        let rows = sqlx::query("SELECT id, provider, identity_kind, discord_token_hash, channel_id, hosted_execution FROM sessions WHERE channel_id = ANY($1) OR COALESCE(hosted_execution#>>'{location,host}', hosted_execution#>>'{launch,host}') = ANY($2) ORDER BY id")
            .bind(ids).bind(hosts).fetch_all(pool).await.map_err(|e| e.to_string())?;
        rows.into_iter()
            .map(|row| {
                let channel: String = row.try_get("channel_id").map_err(|e| e.to_string())?;
                let raw: Option<serde_json::Value> =
                    row.try_get("hosted_execution").map_err(|e| e.to_string())?;
                let mut record = HostedRecord::decode(raw.as_ref());
                if let HostedRecord::Known(r) = &record {
                    let text = |key: &str| {
                        row.try_get::<Option<String>, _>(key)
                            .map_err(|e| e.to_string())
                    };
                    let owner = &r.owner;
                    if owner.channel_id != channel
                        || text("provider")?.as_ref() != Some(&owner.provider)
                        || text("identity_kind")?.as_deref() != Some("discord_channel")
                        || text("discord_token_hash")?.as_ref() != Some(&owner.discord_token_hash)
                    {
                        record = HostedRecord::Unknown(raw.unwrap_or_default());
                    }
                }
                Ok(MigrationRow {
                    id: row.try_get("id").map_err(|e| e.to_string())?,
                    channel: channel.parse::<u64>().map_err(|e| e.to_string())?,
                    record,
                })
            })
            .collect()
    }
}
