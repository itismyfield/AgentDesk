//! Extracted from `services::discord::health` (#3038 Phase A) — verbatim
//! move; behavior unchanged. `/api/discord/send` target parsing and
//! channel/agent/routine-thread target resolution.

use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

/// Canonical public contract for the routed `send` target grammar.
///
/// CLI help and resolver errors share this text so they cannot advertise
/// prefixes that the parser does not implement.
pub const SEND_TARGET_CONTRACT: &str = "Target must be channel:<id>, channel:<name>, or agent:<roleId>; bare channel IDs/names are accepted for compatibility.";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SendTargetResolutionError {
    BadRequest(&'static str),
    NotFound(String),
    Internal(String),
}

fn parse_channel_target_value(target: &str) -> Option<u64> {
    let trimmed = target.trim();
    trimmed
        .parse::<u64>()
        .ok()
        .or_else(|| crate::config::resolve_channel_alias(trimmed))
}

fn parse_agent_target(target: &str) -> Result<Option<&str>, SendTargetResolutionError> {
    let Some(agent_id_raw) = target.strip_prefix("agent:") else {
        return Ok(None);
    };
    let agent_id = agent_id_raw.trim();
    if agent_id.is_empty() {
        return Err(SendTargetResolutionError::BadRequest(SEND_TARGET_CONTRACT));
    }
    Ok(Some(agent_id))
}

async fn resolve_agent_target_channel_id_pg(
    pg_pool: &PgPool,
    agent_id: &str,
) -> Result<u64, SendTargetResolutionError> {
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pg_pool, agent_id)
        .await
        .map_err(|e| {
            SendTargetResolutionError::Internal(format!("agent lookup failed for {agent_id}: {e}"))
        })?
        .ok_or_else(|| {
            SendTargetResolutionError::NotFound(format!("unknown agent target: {agent_id}"))
        })?;
    let channel_target = bindings.primary_channel().ok_or_else(|| {
        SendTargetResolutionError::NotFound(format!(
            "agent target has no primary channel: {agent_id}"
        ))
    })?;

    parse_channel_target_value(&channel_target).ok_or_else(|| {
        SendTargetResolutionError::Internal(format!(
            "agent target resolved to invalid channel: {channel_target}"
        ))
    })
}

pub(super) async fn routine_thread_parent_hint(
    pg_pool: Option<&PgPool>,
    thread_channel_id: ChannelId,
) -> Option<ChannelId> {
    let Some(pg_pool) = pg_pool else {
        return None;
    };

    let (agent_id, provider, model) =
        match sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
            r#"
        SELECT agent_id, provider, model
          FROM routines
         WHERE discord_thread_id = $1
           AND agent_id IS NOT NULL
           AND status <> 'detached'
         ORDER BY updated_at DESC
         LIMIT 1
        "#,
        )
        .bind(thread_channel_id.get().to_string())
        .fetch_optional(pg_pool)
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(
                    "routine thread auth lookup failed for {}: {}",
                    thread_channel_id.get(),
                    error
                );
                return None;
            }
        };

    // The thread was opened under the routine's provider route, which need not be the primary channel.
    use adk_engine::services::routines::provider_choice::{AgentProviderChannels, ProviderChoice};
    let channel = match AgentProviderChannels::load(pg_pool, &agent_id)
        .await
        .and_then(|channels| channels.route(&agent_id, &ProviderChoice { provider, model }))
    {
        Ok(route) => route.channel,
        Err(error) => {
            tracing::warn!("routine thread auth found no parent route for {agent_id}: {error}");
            return None;
        }
    };
    let Some(parent_channel_id) = parse_channel_target_value(&channel) else {
        tracing::warn!(
            "routine thread auth found invalid parent channel for {agent_id}: {channel}"
        );
        return None;
    };
    Some(ChannelId::new(parent_channel_id))
}

fn resolve_channel_target(target: &str) -> Result<u64, SendTargetResolutionError> {
    let channel_target = match target.strip_prefix("channel:") {
        Some(channel_target) => channel_target,
        None if target.contains(':') => {
            return Err(SendTargetResolutionError::BadRequest(SEND_TARGET_CONTRACT));
        }
        None => target,
    };
    parse_channel_target_value(channel_target)
        .ok_or(SendTargetResolutionError::BadRequest(SEND_TARGET_CONTRACT))
}

pub(super) async fn resolve_send_target_channel_id_with_backends(
    pg_pool: Option<&PgPool>,
    target: &str,
) -> Result<u64, SendTargetResolutionError> {
    match parse_agent_target(target)? {
        Some(agent_id) => {
            if let Some(pg_pool) = pg_pool {
                return resolve_agent_target_channel_id_pg(pg_pool, agent_id).await;
            }

            Err(SendTargetResolutionError::Internal(
                "postgres pool unavailable during agent lookup".to_string(),
            ))
        }
        None => resolve_channel_target(target),
    }
}

#[cfg(test)]
mod send_target_parse_tests {
    //! #3038 Phase A characterization tests — pin the send-target parsing
    //! branches (`parse_channel_target_value` / `parse_agent_target`) before
    //! the health.rs directory decomposition.

    use super::{
        SEND_TARGET_CONTRACT, SendTargetResolutionError, parse_agent_target, resolve_channel_target,
    };

    #[test]
    fn published_target_contract_matches_parser_prefixes() {
        let root_result = tempfile::tempdir();
        assert!(
            root_result.is_ok(),
            "create temporary AgentDesk root for target contract test: {:?}",
            root_result.as_ref().err()
        );
        let Some(root) = root_result.ok() else {
            return;
        };
        let _root_guard = crate::config::set_agentdesk_root_for_test(root.path());
        let config_dir = root.path().join("config");
        assert!(
            std::fs::create_dir_all(&config_dir).is_ok(),
            "create target contract test config directory"
        );
        crate::services::discord::agentdesk_config::write_bindings_for_test(
            root.path(),
            serde_json::json!([
                {"id": "supported", "name": "Supported", "provider": "claude", "channels": {"claude": {"id": "4225000", "name": "supported-alias"}}},
                {"id": "user-alias", "name": "User alias", "provider": "claude", "channels": {"claude": {"id": "4225001", "name": "user:4225"}}},
                {"id": "role-alias", "name": "Role alias", "provider": "claude", "channels": {"claude": {"id": "4225002", "name": "role:backend-dev"}}}
            ]),
        );

        assert_eq!(resolve_channel_target("channel:123"), Ok(123));
        assert_eq!(resolve_channel_target("123"), Ok(123));
        assert_eq!(
            resolve_channel_target("channel:supported-alias"),
            Ok(4225000)
        );
        assert_eq!(resolve_channel_target("supported-alias"), Ok(4225000));
        assert_eq!(
            parse_agent_target("agent:backend-dev"),
            Ok(Some("backend-dev"))
        );

        for unsupported in ["user:4225", "role:backend-dev"] {
            assert_eq!(
                resolve_channel_target(unsupported),
                Err(SendTargetResolutionError::BadRequest(SEND_TARGET_CONTRACT)),
                "unsupported target prefix must not be advertised: {unsupported}"
            );
        }
        assert!(SEND_TARGET_CONTRACT.contains("channel:<id>"));
        assert!(SEND_TARGET_CONTRACT.contains("channel:<name>"));
        assert!(SEND_TARGET_CONTRACT.contains("agent:<roleId>"));
        assert!(!SEND_TARGET_CONTRACT.contains("user:<id>"));
        assert!(!SEND_TARGET_CONTRACT.contains("role:<name>"));
    }

    async fn routine_db() -> (crate::db::test_postgres_db::TestPostgresDb, super::PgPool) {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx)
                 VALUES ('split-agent', 'split agent', 'claude', '6551001', '6551002');
             INSERT INTO routines (id, script_ref, name, agent_id, provider, discord_thread_id, status)
                 VALUES ('codex-routine', 'r.js', 'codex routine', 'split-agent', 'codex', '6551009', 'enabled'),
                        ('gone-routine', 'r.js', 'gone routine', 'split-agent', 'codex', '6551010', 'detached');",
        )
        .execute(&pool)
        .await
        .unwrap();
        (db, pool)
    }

    #[test]
    fn routine_hint_cannot_replace_verified_parent_after_failed_send_pg() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        use crate::services::discord::{
            health::HealthRegistry,
            http::{edit_channel_message, send_channel_message},
            outbound::send_gate::attempt_manual_delivery,
            session_runtime::timed_channel_read,
            test_fixtures::discord_http::MockDiscord,
        };
        isolated(|| {
            let fixture = Fixture::new();
            let config = "agents:
  - id: actual
    name: Actual
    link_previews: true
    channels:
      claude: {id: '6551003'}
  - id: split-agent
    name: Split
    channels:
      codex: {id: '6551002'}";
            fixture.install(config, config);
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let (db, pool) = routine_db().await;
                let mock = MockDiscord::start_with(std::sync::Arc::new(|_, path| {
                    path.ends_with("/channels/6551009").then(|| (200, serde_json::json!({
                        "id": "6551009", "type": 11, "guild_id": "42", "name": "routine", "parent_id": "6551003"
                    })))
                })).await;
                let thread = super::ChannelId::new(6551009);
                timed_channel_read(&mock.http, thread, "routine_thread").await.unwrap();
                let text = "https://example.test";
                let message = send_channel_message(&mock.http, thread, text, true).await.unwrap();
                let result = attempt_manual_delivery(&HealthRegistry::new(), Some(&pool),
                    ("channel:6551009", text, "routine-runtime", "command"), (None, None), Default::default()).await;
                assert!(result.is_err());
                edit_channel_message(&mock.http, thread, message.id, text, true).await.unwrap();
                let writes = mock.requests_for(thread.get());
                for method in ["POST ", "PATCH "] {
                    let write = writes.iter().find(|line| line.starts_with(method)).unwrap();
                    let payload: serde_json::Value = serde_json::from_str(write.splitn(3, ' ').nth(2).unwrap()).unwrap();
                    assert_eq!(payload["flags"], 0, "{method}");
                }
                pool.close().await;
                db.drop().await;
            });
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn routine_thread_hint_follows_the_routine_provider_channel_pg() {
        let (db, pool) = routine_db().await;
        let hint =
            |thread| super::routine_thread_parent_hint(Some(&pool), super::ChannelId::new(thread));

        assert_eq!(hint(6551009).await, Some(super::ChannelId::new(6551002)));
        assert_eq!(hint(6551010).await, None);
        assert_eq!(hint(6551011).await, None);

        pool.close().await;
        db.drop().await;
    }
}
