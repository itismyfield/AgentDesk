use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityConflictKind, SessionIdentityKind,
    upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::hosted_execution::test_support::{
    TOKEN, expected, future_schema, location, owner, pending, record, wire,
};
use crate::db::dispatched_sessions::hosted_execution::*;
use crate::db::dispatched_sessions::{HookSessionUpsert, reset_provider_session_pg};
use crate::services::dispatched_sessions::hosted_cleanup::delete_session_by_key_pg;
use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_with_probe_pg;
use crate::services::session_host::{self, SessionPresence};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool};

struct CanonicalIdentityPgDatabase {
    _lifecycle: crate::db::postgres::PostgresTestLifecycleGuard,
    admin_url: String,
    database_name: String,
    database_url: String,
}

impl CanonicalIdentityPgDatabase {
    async fn create() -> Option<Self> {
        let base = crate::db::postgres::postgres_test_database_url_base()
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for canonical identity PG tests");
        let lifecycle = crate::db::postgres::lock_test_lifecycle();
        let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "postgres".to_string());
        let admin_url = format!("{base}/{admin_db}");
        let database_name = format!(
            "agentdesk_canonical_identity_{}",
            uuid::Uuid::new_v4().simple()
        );
        let database_url = format!("{base}/{database_name}");
        crate::db::postgres::create_test_database(
            &admin_url,
            &database_name,
            "canonical identity pg",
        )
        .await
        .expect("create canonical identity postgres test db");
        Some(Self {
            _lifecycle: lifecycle,
            admin_url,
            database_name,
            database_url,
        })
    }

    async fn migrate(&self) -> sqlx::PgPool {
        crate::db::postgres::connect_test_pool_and_migrate(
            &self.database_url,
            "canonical identity pg",
        )
        .await
        .expect("connect + migrate canonical identity postgres test db")
    }

    async fn drop(self) {
        crate::db::postgres::drop_test_database(
            &self.admin_url,
            &self.database_name,
            "canonical identity pg",
        )
        .await
        .expect("drop canonical identity postgres test db");
    }
}

pub(crate) fn params<'a>(key: &'a str, channel_id: &'a str) -> HookSessionUpsert<'a> {
    HookSessionUpsert {
        session_key: key,
        instance_id: Some("test-node"),
        agent_id: None,
        provider: "claude",
        status: "idle",
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        thread_channel_id: None,
        channel_id: Some(channel_id),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    }
}

fn identity<'a>(channel_id: &'a str) -> CanonicalSessionIdentity<'a> {
    CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: "discord_0123456789abcdef",
        channel_id,
    }
}

async fn actor_pin_session_snapshot(pool: &sqlx::PgPool, key: &str) -> serde_json::Value {
    sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .expect("snapshot every session column")
}

#[tokio::test]
async fn canonical_identity_concurrent_upsert_and_alias_resolution_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let first_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-same-name";
    let second_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-same-name";
    let channel_id = "1111111111111111411";

    let (first, second) = tokio::join!(
        upsert_hook_session_with_identity_pg(
            &pool,
            params(first_key, channel_id),
            Some(identity(channel_id))
        ),
        upsert_hook_session_with_identity_pg(
            &pool,
            params(second_key, channel_id),
            Some(identity(channel_id))
        ),
    );
    let first = first.expect("first canonical upsert");
    let second = second.expect("second canonical upsert");
    assert_eq!(first.inserted as u8 + second.inserted as u8, 1);
    assert_eq!(first.session_key, second.session_key);

    let row_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions
         WHERE provider = 'claude'
           AND discord_token_hash = 'discord_0123456789abcdef'
           AND channel_id = $1
           AND identity_kind = 'discord_channel'",
    )
    .bind(channel_id)
    .fetch_one(&pool)
    .await
    .expect("count canonical rows");
    assert_eq!((row_count, channel_id == "1111111111111111411"), (1, true));

    let alias_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM session_key_aliases
         WHERE session_key IN ($1, $2)",
    )
    .bind(first_key)
    .bind(second_key)
    .fetch_one(&pool)
    .await
    .expect("count locator aliases");
    assert_eq!(alias_count, 1);

    for locator in [first_key, second_key] {
        let resolved = crate::db::dispatched_session_canonical_identity::resolve_session_key_pg(
            &pool, locator,
        )
        .await
        .expect("resolve primary or alias locator");
        assert_eq!(resolved.as_deref(), Some(first.session_key.as_str()));
    }

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_promotes_unique_operational_legacy_row_among_stale_shells_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let channel_id = "1480595161500000004";
    let live_key = "claude/discord_0123456789abcdef/mac-book:AgentDesk-claude-live-survivor";
    let stale_key = "claude/discord_0123456789abcdef/mac-mini:AgentDesk-claude-live-survivor";
    sqlx::query(
        "INSERT INTO sessions (
             session_key, provider, status, channel_id, raw_provider_session_id
         ) VALUES ($1, 'claude', 'idle', $3, 'provider-session-current'),
                  ($2, 'claude', 'disconnected', $3, NULL)",
    )
    .bind(live_key)
    .bind(stale_key)
    .bind(channel_id)
    .execute(&pool)
    .await
    .expect("seed operational and stale legacy rows");

    let outcome = upsert_hook_session_with_identity_pg(
        &pool,
        params(live_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("promote the unique operational legacy row");
    assert!(!outcome.inserted);
    assert_eq!(outcome.session_key, live_key);

    let promoted: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT identity_kind, discord_token_hash
         FROM sessions WHERE session_key = $1",
    )
    .bind(live_key)
    .fetch_one(&pool)
    .await
    .expect("load promoted survivor");
    assert_eq!(promoted.0.as_deref(), Some("discord_channel"));
    assert_eq!(promoted.1.as_deref(), Some("discord_0123456789abcdef"));

    let stale_identity: Option<String> =
        sqlx::query_scalar("SELECT identity_kind FROM sessions WHERE session_key = $1")
            .bind(stale_key)
            .fetch_one(&pool)
            .await
            .expect("load untouched stale shell");
    assert_eq!(stale_identity, None);

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_locator_collision_never_reassigns_channel_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let colliding_key =
        "claude/discord_0123456789abcdef/same-host:AgentDesk-claude-sanitized-or-truncated";
    let first_channel_id = "1479671299100000009";
    let second_channel_id = "1479671299100000010";

    upsert_hook_session_with_identity_pg(
        &pool,
        params(colliding_key, first_channel_id),
        Some(identity(first_channel_id)),
    )
    .await
    .expect("seed first canonical channel");
    let error = upsert_hook_session_with_identity_pg(
        &pool,
        params(colliding_key, second_channel_id),
        Some(identity(second_channel_id)),
    )
    .await
    .expect_err("same locator must not be reassigned to another channel");
    assert_eq!(
        error.conflict_kind(),
        Some(SessionIdentityConflictKind::OwnershipMismatch)
    );

    let owner: (String, String) = sqlx::query_as(
        "SELECT channel_id, discord_token_hash FROM sessions WHERE session_key = $1",
    )
    .bind(colliding_key)
    .fetch_one(&pool)
    .await
    .expect("load collision owner");
    assert_eq!(owner.0, first_channel_id);
    assert_eq!(owner.1, "discord_0123456789abcdef");

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_resolver_requires_convergent_exact_alias_and_canonical_evidence_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let canonical_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-canonical-owner";
    let conflicting_key =
        "claude/discord_fedcba9876543210/host-b:AgentDesk-claude-conflicting-owner";
    let channel_id = "1479671299100000000";

    upsert_hook_session_with_identity_pg(
        &pool,
        params(canonical_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("seed canonical owner");
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, channel_id)
         VALUES ($1, 'claude', 'disconnected', '999')",
    )
    .bind(conflicting_key)
    .execute(&pool)
    .await
    .expect("seed conflicting exact locator");

    let resolved =
        crate::db::dispatched_session_canonical_identity::resolve_session_key_with_identity_pg(
            &pool,
            "missing-exact-locator",
            Some("claude"),
            Some(identity(channel_id)),
        )
        .await
        .expect("unique canonical fallback resolves");
    assert_eq!(resolved.as_deref(), Some(canonical_key));

    let error =
        crate::db::dispatched_session_canonical_identity::resolve_session_key_with_identity_pg(
            &pool,
            conflicting_key,
            Some("claude"),
            Some(identity(channel_id)),
        )
        .await
        .expect_err("conflicting exact and canonical evidence must fail closed");
    assert_eq!(
        error.conflict_kind(),
        Some(SessionIdentityConflictKind::EvidenceDivergence)
    );

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_alias_delete_targets_primary_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let primary_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-delete-primary";
    let alias_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-delete-primary";
    let channel_id = "1479671299100000015";

    upsert_hook_session_with_identity_pg(
        &pool,
        params(primary_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("seed delete owner");
    upsert_hook_session_with_identity_pg(
        &pool,
        params(alias_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("preserve delete alias");
    let retired = wire(&record(&owner(channel_id), "n1", HostedState::Retired));
    set_raw(&pool, primary_key, Some(retired)).await;
    let owner_id: i64 = sqlx::query_scalar("SELECT id FROM sessions WHERE session_key = $1")
        .bind(primary_key)
        .fetch_one(&pool)
        .await
        .expect("load delete owner id");

    let result = delete_session_by_key_pg(&pool, alias_key)
        .await
        .expect("delete primary through alias");
    assert_eq!(result.session_id, Some(owner_id));
    assert_eq!(result.deleted, 1);
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE id = $1")
        .bind(owner_id)
        .fetch_one(&pool)
        .await
        .expect("count deleted owner");
    assert_eq!(remaining, 0);
    let alias_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_key_aliases WHERE session_key = $1")
            .bind(alias_key)
            .fetch_one(&pool)
            .await
            .expect("count cascaded alias");
    assert_eq!(alias_count, 0);

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_ambiguous_mutations_fail_closed_without_row_change_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let locator = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-ambiguous-write";
    let alias_owner_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-ambiguous-owner";
    let channel_id = "1479671299100000016";

    upsert_hook_session_with_identity_pg(
        &pool,
        HookSessionUpsert {
            claude_session_id: Some("primary-selector"),
            raw_provider_session_id: Some("primary-raw"),
            ..params(locator, channel_id)
        },
        Some(identity(channel_id)),
    )
    .await
    .expect("seed exact mutation owner");
    let alias_owner_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (
             session_key, provider, status, claude_session_id, raw_provider_session_id
         ) VALUES ($1, 'claude', 'idle', 'alias-selector', 'alias-raw')
         RETURNING id",
    )
    .bind(alias_owner_key)
    .fetch_one(&pool)
    .await
    .expect("seed alternate alias owner");
    sqlx::query("DROP TRIGGER trg_session_key_aliases_locator_namespace ON session_key_aliases")
        .execute(&pool)
        .await
        .expect("disable namespace trigger for corrupted evidence fixture");
    sqlx::query("DELETE FROM session_locator_namespace WHERE session_key = $1")
        .bind(locator)
        .execute(&pool)
        .await
        .expect("release fixture locator claim");
    sqlx::query("INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)")
        .bind(locator)
        .bind(alias_owner_id)
        .execute(&pool)
        .await
        .expect("seed conflicting alias evidence");

    assert!(
        reset_provider_session_pg(&pool, locator, false)
            .await
            .is_err()
    );
    assert!(delete_session_by_key_pg(&pool, locator).await.is_err());
    let unchanged: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT session_key, claude_session_id, raw_provider_session_id
         FROM sessions
         WHERE session_key IN ($1, $2)
         ORDER BY session_key",
    )
    .bind(locator)
    .bind(alias_owner_key)
    .fetch_all(&pool)
    .await
    .expect("load unchanged conflicting rows");
    assert_eq!(unchanged.len(), 2);
    assert!(
        unchanged.iter().any(|row| {
            row.0 == locator && row.1 == "primary-selector" && row.2 == "primary-raw"
        })
    );
    assert!(unchanged.iter().any(|row| {
        row.0 == alias_owner_key && row.1 == "alias-selector" && row.2 == "alias-raw"
    }));

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_manual_rebind_provider_mismatch_fails_closed_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let primary_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-rebind-owner";
    let alias_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-rebind-owner";
    let channel_id = "1479671299100000012";

    upsert_hook_session_with_identity_pg(
        &pool,
        params(primary_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("seed manual rebind owner");
    upsert_hook_session_with_identity_pg(
        &pool,
        params(alias_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("preserve manual rebind owner alias");

    let primary_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE session_key IN ($1, $2)")
            .bind(primary_key)
            .bind(alias_key)
            .fetch_one(&pool)
            .await
            .expect("count provider-owned rows");
    assert_eq!(primary_count, 1);

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_namespace_trigger_blocks_old_primary_on_alias_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let primary_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-trigger-primary";
    let alias_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-trigger-primary";
    let channel_id = "1479671299100000008";

    upsert_hook_session_with_identity_pg(
        &pool,
        params(primary_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("seed trigger primary");
    upsert_hook_session_with_identity_pg(
        &pool,
        params(alias_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("preserve trigger alias");

    let error = sqlx::query(
        "INSERT INTO sessions (session_key, provider, status)
         VALUES ($1, 'claude', 'idle')
         ON CONFLICT(session_key) DO UPDATE SET status = EXCLUDED.status",
    )
    .bind(alias_key)
    .execute(&pool)
    .await
    .expect_err("old direct writer must not claim alias locator");
    assert_eq!(
        error
            .as_database_error()
            .and_then(|database_error| database_error.constraint()),
        Some("session_locator_namespace")
    );
    let primary_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE session_key IN ($1, $2)")
            .bind(primary_key)
            .bind(alias_key)
            .fetch_one(&pool)
            .await
            .expect("count trigger-protected rows");
    assert_eq!(primary_count, 1);

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_namespace_claim_follows_key_update_and_delete_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let old_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-claim-old";
    let new_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-claim-new";

    let session_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status)
         VALUES ($1, 'claude', 'idle') RETURNING id",
    )
    .bind(old_key)
    .fetch_one(&pool)
    .await
    .expect("seed claim owner");
    sqlx::query("UPDATE sessions SET session_key = $2 WHERE id = $1")
        .bind(session_id)
        .bind(new_key)
        .execute(&pool)
        .await
        .expect("move primary locator claim");
    let old_claim: Option<String> = sqlx::query_scalar(
        "SELECT owner_kind FROM session_locator_namespace WHERE session_key = $1",
    )
    .bind(old_key)
    .fetch_optional(&pool)
    .await
    .expect("load released old claim");
    assert_eq!(old_claim, None);
    let new_claim: String = sqlx::query_scalar(
        "SELECT owner_kind FROM session_locator_namespace WHERE session_key = $1",
    )
    .bind(new_key)
    .fetch_one(&pool)
    .await
    .expect("load moved primary claim");
    assert_eq!(new_claim, "primary");

    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(session_id)
        .execute(&pool)
        .await
        .expect("delete primary locator owner");
    let released_claim: Option<String> = sqlx::query_scalar(
        "SELECT owner_kind FROM session_locator_namespace WHERE session_key = $1",
    )
    .bind(new_key)
    .fetch_optional(&pool)
    .await
    .expect("load released deleted claim");
    assert_eq!(released_claim, None);

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_namespace_primary_alias_race_has_one_owner_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let owner_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-race-owner";
    let racing_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-race-key";
    let channel_id = "1479671299100000011";
    let owner_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, channel_id)
         VALUES ($1, 'claude', 'idle', $2) RETURNING id",
    )
    .bind(owner_key)
    .bind(channel_id)
    .fetch_one(&pool)
    .await
    .expect("seed race alias owner");

    let primary = sqlx::query(
        "INSERT INTO sessions (session_key, provider, status)
         VALUES ($1, 'claude', 'idle')",
    )
    .bind(racing_key)
    .execute(&pool);
    let alias =
        sqlx::query("INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)")
            .bind(racing_key)
            .bind(owner_id)
            .execute(&pool);
    let (primary, alias) = tokio::join!(primary, alias);
    assert_eq!(primary.is_ok() as u8 + alias.is_ok() as u8, 1);
    let failed = if primary.is_err() {
        primary.expect_err("primary loses race")
    } else {
        alias.expect_err("alias loses race")
    };
    assert_eq!(
        failed
            .as_database_error()
            .and_then(|database_error| database_error.constraint()),
        Some("session_locator_namespace")
    );
    let primary_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE session_key = $1")
            .bind(racing_key)
            .fetch_one(&pool)
            .await
            .expect("count racing primary owner");
    let alias_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_key_aliases WHERE session_key = $1")
            .bind(racing_key)
            .fetch_one(&pool)
            .await
            .expect("count racing alias owner");
    assert_eq!(primary_count + alias_count, 1);
    assert!(
        crate::db::dispatched_session_canonical_identity::resolve_session_key_pg(&pool, racing_key)
            .await
            .expect("resolve race winner")
            .is_some()
    );

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_provider_token_thread_and_scheduled_dimensions_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let parent_id = "1479671299100000002";
    let thread_id = "1479671299100000003";
    let same_name = "AgentDesk-claude-name-collision";
    let first_key = format!("claude/discord_0123456789abcdef/host-a:{same_name}");
    let thread_key = format!("claude/discord_0123456789abcdef/host-b:{same_name}");
    let token_key = format!("claude/discord_fedcba9876543210/host-c:{same_name}");
    let provider_key = format!("codex/discord_0123456789abcdef/host-d:{same_name}");
    let scheduled_key = format!("claude/discord_0123456789abcdef/host-e:{same_name}");

    upsert_hook_session_with_identity_pg(
        &pool,
        params(&first_key, parent_id),
        Some(identity(parent_id)),
    )
    .await
    .expect("insert parent channel");
    upsert_hook_session_with_identity_pg(
        &pool,
        params(&thread_key, thread_id),
        Some(identity(thread_id)),
    )
    .await
    .expect("insert exact thread snowflake");

    let different_token = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: "discord_fedcba9876543210",
        channel_id: parent_id,
    };
    upsert_hook_session_with_identity_pg(
        &pool,
        params(&token_key, parent_id),
        Some(different_token),
    )
    .await
    .expect("same channel under another bot token is distinct");

    let mut codex_params = params(&provider_key, parent_id);
    codex_params.provider = "codex";
    upsert_hook_session_with_identity_pg(&pool, codex_params, Some(identity(parent_id)))
        .await
        .expect("same channel under another provider is distinct");

    let scheduled = CanonicalSessionIdentity {
        kind: SessionIdentityKind::ScheduledSnapshot,
        discord_token_hash: "discord_0123456789abcdef",
        channel_id: parent_id,
    };
    upsert_hook_session_with_identity_pg(&pool, params(&scheduled_key, parent_id), Some(scheduled))
        .await
        .expect("scheduled snapshot is outside ordinary uniqueness");

    let ordinary_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE identity_kind = 'discord_channel'")
            .fetch_one(&pool)
            .await
            .expect("count ordinary canonical rows");
    assert_eq!(ordinary_count, 4);
    let scheduled_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE identity_kind = 'scheduled_snapshot'",
    )
    .fetch_one(&pool)
    .await
    .expect("count explicit scheduled rows");
    assert_eq!(scheduled_count, 1);

    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_migration_backfills_only_unique_legacy_tuple_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let unique_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, channel_id)
         VALUES ('claude/discord_aaaaaaaaaaaaaaaa/host:AgentDesk-claude-unique',
                 'claude', 'disconnected', '101') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("seed unique legacy row after migration");
    let scheduled_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, channel_id)
         VALUES ('claude/discord_aaaaaaaaaaaaaaaa/host:AgentDesk-claude-scheduled-smsg_abc',
                 'claude', 'disconnected', '303') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("seed scheduled snapshot legacy row after migration");
    for host in ["host-a", "host-b"] {
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, channel_id)
             VALUES ($1, 'claude', 'disconnected', '202')",
        )
        .bind(format!(
            "claude/discord_bbbbbbbbbbbbbbbb/{host}:AgentDesk-claude-ambiguous"
        ))
        .execute(&pool)
        .await
        .expect("seed ambiguous legacy row after migration");
    }

    let migration =
        include_str!("../../../migrations/postgres/0101_canonical_discord_session_identity.sql");
    let backfill = migration
        .split("WITH eligible AS (")
        .nth(1)
        .expect("0100 migration contains backfill");
    sqlx::raw_sql(AssertSqlSafe(format!("WITH eligible AS ({backfill}")))
        .execute(&pool)
        .await
        .expect("rerun idempotent migration backfill");

    let unique: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT identity_kind, discord_token_hash FROM sessions WHERE id = $1")
            .bind(unique_id)
            .fetch_one(&pool)
            .await
            .expect("load unique backfill row");
    assert_eq!(unique.0.as_deref(), Some("discord_channel"));
    assert_eq!(unique.1.as_deref(), Some("discord_aaaaaaaaaaaaaaaa"));

    let scheduled: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT identity_kind, discord_token_hash FROM sessions WHERE id = $1")
            .bind(scheduled_id)
            .fetch_one(&pool)
            .await
            .expect("load scheduled snapshot legacy row");
    assert_eq!(scheduled, (None, None));

    let ambiguous_promoted: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions
         WHERE channel_id = '202' AND identity_kind IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("count ambiguous promoted rows");
    assert_eq!(ambiguous_promoted, 0);

    test_db.drop().await;
}

async fn insert_session(pool: &PgPool, key: &str, status: &str, thread: Option<&str>) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, thread_channel_id, last_heartbeat)
         VALUES ($1, 'claude', $2, $3, NOW() - INTERVAL '2 hours') RETURNING id",
    )
    .bind(key)
    .bind(status)
    .bind(thread)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(crate) async fn set_raw(pool: &PgPool, key: &str, raw: Option<Value>) {
    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
        .bind(key)
        .bind(raw)
        .execute(pool)
        .await
        .unwrap();
}

async fn remaining_keys(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT session_key FROM sessions ORDER BY session_key")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn set_identity(pool: &PgPool, key: &str, channel_id: &str) {
    sqlx::query(
        "UPDATE sessions SET identity_kind = 'discord_channel', discord_token_hash = $2,
                channel_id = $3
         WHERE session_key = $1",
    )
    .bind(key)
    .bind(TOKEN)
    .bind(channel_id)
    .execute(pool)
    .await
    .unwrap();
}

fn retention_rows(prefix: &str, base: &str) -> Vec<(String, Option<String>, Option<Value>)> {
    let names = [
        "a-legacy",
        "b-retired",
        "c-pending",
        "d-bound",
        "e-future",
        "f-json-null",
        "g-retired-extra",
        "h-retired-other-owner",
        "i-retired-no-identity",
    ];
    let rows = names.into_iter().enumerate().map(|(index, name)| {
        let channel = format!("{base}{index}");
        let owner = owner(&channel);
        let mut retired = wire(&record(&owner, "n1", HostedState::Retired));
        let raw = match name {
            "a-legacy" => None,
            "c-pending" => Some(wire(&record(&owner, "n1", HostedState::Pending))),
            "d-bound" => Some(wire(&record(&owner, "n1", HostedState::Bound))),
            "e-future" => Some(future_schema(&owner)),
            "f-json-null" => Some(Value::Null),
            "g-retired-extra" => {
                retired["lease"] = json!(1);
                Some(retired)
            }
            "h-retired-other-owner" => {
                Some(wire(&record(&owner_other(), "n1", HostedState::Retired)))
            }
            _ => Some(retired),
        };
        let identity = (name != "i-retired-no-identity").then_some(channel);
        (format!("{prefix}{name}"), identity, raw)
    });
    rows.collect()
}

async fn seed_retention(pool: &PgPool, prefix: &str, base: &str, status: &str, thread: bool) {
    for (index, (key, channel, raw)) in retention_rows(prefix, base).into_iter().enumerate() {
        let thread = thread.then(|| format!("15006283718294283{index:02}"));
        insert_session(pool, &key, status, thread.as_deref()).await;
        if let Some(channel) = channel {
            set_identity(pool, &key, &channel).await;
        }
        set_raw(pool, &key, raw).await;
    }
}

const KEPT: [&str; 8] = [
    "a-legacy",
    "c-pending",
    "d-bound",
    "e-future",
    "f-json-null",
    "g-retired-extra",
    "h-retired-other-owner",
    "i-retired-no-identity",
];

#[tokio::test]
async fn hosted_execution_explicit_delete_refuses_live_and_unknown_rows_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_retention(&pool, "del-", "4000", "idle", false).await;
    for name in KEPT {
        let key = format!("del-{name}");
        let error = delete_session_by_key_pg(&pool, &key).await.err();
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("hosted execution")),
            "{key}: {error:?}"
        );
    }
    let result = delete_session_by_key_pg(&pool, "del-b-retired")
        .await
        .unwrap();
    assert!(result.session_id.is_some());
    assert_eq!(result.deleted, 1);
    let kept: Vec<String> = KEPT.iter().map(|name| format!("del-{name}")).collect();
    assert_eq!(remaining_keys(&pool).await, kept);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn hosted_execution_cleanup_keeps_null_rows_with_a_non_tmux_host_marker_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let names = [
        "absent",
        "tmux",
        "herdr_core",
        "process",
        "zellij",
        "unreadable",
        "non-utf8",
        "alias",
    ];
    for site in ["gc", "explicit"] {
        let name_of = |name: &str| format!("AgentDesk-claude-{site}-{name}");
        let key = |name: &str| format!("test-host:{}", name_of(name));
        for (index, name) in names.into_iter().enumerate() {
            let thread = format!("15006283718294284{index:02}");
            let id = insert_session(&pool, &key(name), "disconnected", Some(&thread)).await;
            let marker = |name: &str| session_host::session_temp_path(&name_of(name), "host_kind");
            match name {
                "absent" => {}
                "unreadable" => std::fs::create_dir(marker(name)).unwrap(),
                "non-utf8" => std::fs::write(marker(name), [0xff, 0xfe]).unwrap(),
                "alias" => {
                    sqlx::query(
                        "INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)",
                    )
                    .bind(key("alias-old"))
                    .bind(id)
                    .execute(&pool)
                    .await
                    .unwrap();
                    std::fs::write(marker("alias-old"), "herdr_core").unwrap();
                }
                _ => std::fs::write(marker(name), name).unwrap(),
            }
        }
        match site {
            "gc" => {
                let deleted = gc_stale_thread_sessions_with_probe_pg(&pool, |_| async {
                    panic!("unverified row reached the cleanup witness");
                })
                .await;
                assert!(deleted.is_empty());
            }
            _ => {
                for name in names {
                    assert!(
                        delete_session_by_key_pg(&pool, &key(name)).await.is_err(),
                        "{name}"
                    );
                }
            }
        }
        let mut kept: Vec<String> = names.into_iter().map(key).collect();
        kept.sort();
        assert_eq!(remaining_keys(&pool).await, kept, "{site}");
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;
    db.drop().await;
}

async fn seed_canonical(pool: &PgPool, key: &str, channel_id: &str) {
    upsert_hook_session_with_identity_pg(pool, params(key, channel_id), Some(identity(channel_id)))
        .await
        .unwrap();
}

async fn observe(pool: &PgPool, key: &str) -> HostedObservation {
    match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
        HostedLookup::Found(observation) => observation,
        other => panic!("{key}: {other:?}"),
    }
}

fn owner_other() -> HostedOwner {
    owner("1479671299752000000")
}

pub(crate) async fn raw_of(pool: &PgPool, key: &str) -> Option<Value> {
    sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn hosted_execution_cas_writes_only_the_observed_value_and_nonce_pg() {
    use HostedCasOutcome::{Stale, Written};
    use HostedTransitionError as E;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = "1479671299260000000";
    let key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-cas";
    seed_canonical(&pool, key, channel).await;
    let owner = owner(channel);
    let (loc, evidence) = (location("pane-1"), expected("n1", 100));

    let legacy = observe(&pool, key).await;
    assert_eq!(
        install_pending_pg(&pool, &legacy, pending(&owner, "n1")).await,
        Ok(Written)
    );
    assert_eq!(
        install_pending_pg(&pool, &legacy, pending(&owner, "n1b")).await,
        Ok(Stale)
    );
    assert_eq!(raw_of(&pool, key).await, Some(wire(&pending(&owner, "n1"))));

    let fresh = observe(&pool, key).await;
    let mut foreign_nonce = evidence.clone();
    foreign_nonce.binding_nonce = "n2".into();
    let mut zero_pid = evidence.clone();
    zero_pid.root.pid = 0;
    let mut tmux_location = loc.clone();
    tmux_location.host = "tmux".into();
    for (bad_loc, bad) in [
        (loc.clone(), foreign_nonce),
        (loc.clone(), zero_pid),
        (tmux_location, evidence.clone()),
    ] {
        let refused = record_launch_evidence_pg(&pool, &fresh, &owner, "n1", bad_loc, bad);
        assert_eq!(refused.await, Err(E::Incomplete));
    }
    assert_eq!(raw_of(&pool, key).await, Some(wire(&pending(&owner, "n1"))));
    let other =
        record_launch_evidence_pg(&pool, &fresh, &owner, "n0", loc.clone(), evidence.clone());
    assert_eq!(other.await, Err(E::NonceMismatch));
    assert_eq!(
        bind_pg(&pool, &fresh, &owner, "n1").await,
        Err(E::Incomplete)
    );
    let filled =
        record_launch_evidence_pg(&pool, &fresh, &owner, "n1", loc.clone(), evidence.clone());
    assert_eq!(filled.await, Ok(Written));

    let recorded = observe(&pool, key).await;
    let before = raw_of(&pool, key).await;
    let replaced = expected("n1", 200);
    let overwrite =
        record_launch_evidence_pg(&pool, &recorded, &owner, "n1", loc.clone(), replaced);
    assert_eq!(overwrite.await, Err(E::ExpectedOverwrite));
    let moved =
        record_launch_evidence_pg(&pool, &recorded, &owner, "n1", location("pane-2"), evidence);
    assert_eq!(moved.await, Err(E::ExpectedOverwrite));
    assert_eq!(raw_of(&pool, key).await, before);
    assert_eq!(bind_pg(&pool, &recorded, &owner, "n1").await, Ok(Written));

    let bound_n1 = observe(&pool, key).await;
    assert_eq!(
        retire_pg(&pool, &bound_n1, &owner_other(), "n1").await,
        Err(E::OwnerMismatch)
    );
    assert_eq!(retire_pg(&pool, &bound_n1, &owner, "n1").await, Ok(Written));
    let retired_n1 = observe(&pool, key).await;
    let reuse = install_pending_pg(&pool, &retired_n1, pending(&owner, "n1")).await;
    assert_eq!(reuse, Err(E::NonceMismatch));
    assert_eq!(
        install_pending_pg(&pool, &retired_n1, pending(&owner, "n2")).await,
        Ok(Written)
    );
    let pending_n2 = observe(&pool, key).await;
    let n2 = expected("n2", 300);
    let filled = record_launch_evidence_pg(&pool, &pending_n2, &owner, "n2", loc, n2);
    assert_eq!(filled.await, Ok(Written));
    assert_eq!(
        bind_pg(&pool, &observe(&pool, key).await, &owner, "n2").await,
        Ok(Written)
    );

    let bound_n2 = raw_of(&pool, key).await;
    assert_eq!(retire_pg(&pool, &bound_n1, &owner, "n1").await, Ok(Stale));
    let fresh_n2 = observe(&pool, key).await;
    assert_eq!(
        retire_pg(&pool, &fresh_n2, &owner, "n1").await,
        Err(E::NonceMismatch)
    );
    assert_eq!(raw_of(&pool, key).await, bound_n2);

    set_raw(&pool, key, Some(future_schema(&owner))).await;
    let unknown = observe(&pool, key).await;
    assert!(matches!(unknown.record, HostedRecord::Unknown(_)));
    let over_unknown = install_pending_pg(&pool, &unknown, pending(&owner, "n3")).await;
    assert_eq!(over_unknown, Err(E::UnknownRecord));
    assert_eq!(
        retire_pg(&pool, &unknown, &owner, "n-future").await,
        Err(E::UnknownRecord)
    );
    assert_eq!(raw_of(&pool, key).await, Some(future_schema(&owner)));

    insert_session(&pool, "claude/legacy-only", "idle", None).await;
    let legacy_only = observe(&pool, "claude/legacy-only").await;
    let refused = install_pending_pg(&pool, &legacy_only, pending(&owner, "n4")).await;
    assert_eq!(refused, Ok(Stale));
    assert_eq!(raw_of(&pool, "claude/legacy-only").await, None);
    pool.close().await;
    db.drop().await;
}

async fn await_lock_wait(pool: &PgPool, pattern: &str) {
    let waiting = async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'
                   AND query LIKE $1)",
            )
            .bind(pattern)
            .fetch_one(pool)
            .await
            .unwrap();
            if blocked {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
        .await
        .unwrap_or_else(|_| panic!("no statement blocked on a lock: {pattern}"));
}

fn respelled(raw: Value) -> Value {
    let mut raw = raw;
    raw["schema"] = json!(1.0);
    assert!(matches!(
        HostedRecord::decode(Some(&raw)),
        HostedRecord::Unknown(_)
    ));
    raw
}

async fn set_raw_in(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, key: &str, raw: Value) {
    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
        .bind(key)
        .bind(raw)
        .execute(&mut **tx)
        .await
        .unwrap();
}

#[tokio::test]
async fn hosted_execution_explicit_delete_judges_markers_before_the_row_lock_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let name = |n: &str| format!("AgentDesk-claude-lock-{n}");
    let key = |n: &str| format!("test-host:{}", name(n));
    insert_session(&pool, &key("traced"), "idle", None).await;
    let marker = session_host::session_temp_path(&name("traced"), "host_kind");
    std::fs::write(marker, "herdr_core").unwrap();

    let mut lock = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM sessions WHERE session_key = $1 FOR UPDATE")
        .bind(key("traced"))
        .fetch_all(&mut *lock)
        .await
        .unwrap();
    let traced = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        delete_session_by_key_pg(&pool, &key("traced")),
    )
    .await
    .expect("marker judgement must not wait for the row lock");
    assert!(traced.is_err_and(|error| error.contains("hosted execution")));
    lock.rollback().await.unwrap();

    for (index, n) in ["unchanged", "other-owner", "respelled"]
        .into_iter()
        .enumerate()
    {
        let channel = format!("410{index}");
        let retired = wire(&record(&owner(&channel), "n1", HostedState::Retired));
        insert_session(&pool, &key(n), "idle", None).await;
        set_identity(&pool, &key(n), &channel).await;
        set_raw(&pool, &key(n), Some(retired.clone())).await;
        let change = match n {
            "unchanged" => None,
            "other-owner" => Some(wire(&record(&owner_other(), "n1", HostedState::Retired))),
            _ => Some(respelled(retired)),
        };
        let mut lock = pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM sessions WHERE session_key = $1 FOR UPDATE")
            .bind(key(n))
            .fetch_all(&mut *lock)
            .await
            .unwrap();
        let (task_pool, task_key) = (pool.clone(), key(n));
        let delete =
            tokio::spawn(async move { delete_session_by_key_pg(&task_pool, &task_key).await });
        await_lock_wait(&pool, "%FOR UPDATE%").await;
        if let Some(change) = change.clone() {
            set_raw_in(&mut lock, &key(n), change).await;
        }
        lock.commit().await.unwrap();
        let result = delete.await.unwrap();
        match change {
            None => assert_eq!(result.map(|r| r.deleted), Ok(1), "{n}"),
            Some(change) => {
                assert!(result.is_err_and(|e| e.contains("changed")), "{n}");
                assert_eq!(raw_of(&pool, &key(n)).await, Some(change), "{n}");
            }
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn hosted_execution_thread_gc_resolves_the_host_before_the_tmux_probe_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let prefix = "test-host:AgentDesk-claude-gch-";
    let key = |name: &str| format!("{prefix}{name}");
    seed_retention(&pool, prefix, "4300", "idle", true).await;
    let changed = [
        "then-bound",
        "then-unknown",
        "then-respelled",
        "then-rehomed",
        "then-pending",
    ];
    for (index, name) in ["traced"].into_iter().chain(changed).enumerate() {
        let channel = format!("431{index}");
        let thread = format!("15006283718294285{index:02}");
        insert_session(&pool, &key(name), "idle", Some(&thread)).await;
        set_identity(&pool, &key(name), &channel).await;
        if name != "traced" {
            let record = record(&owner(&channel), "n1", HostedState::Retired);
            set_raw(&pool, &key(name), Some(wire(&record))).await;
        }
    }
    let marker = session_host::session_temp_path("AgentDesk-claude-gch-traced", "host_kind");
    std::fs::write(marker, "herdr_core").unwrap();

    let probed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut deleted = gc_stale_thread_sessions_with_probe_pg(&pool, |probe_key| {
        let (pool, probed) = (pool.clone(), probed.clone());
        async move {
            probed.lock().unwrap().push(probe_key.clone());
            let replacement = match probe_key.strip_prefix(prefix) {
                Some("then-bound") => Some(wire(&record(&owner("4311"), "n2", HostedState::Bound))),
                Some("then-unknown") => Some(future_schema(&owner("4312"))),
                Some("then-respelled") => Some(respelled(wire(&record(
                    &owner("4313"),
                    "n1",
                    HostedState::Retired,
                )))),
                Some("then-rehomed") => {
                    set_identity(&pool, &probe_key, "4316").await;
                    None
                }
                Some("then-pending") => Some(wire(&pending(&owner("4315"), "n2"))),
                _ => None,
            };
            if let Some(raw) = replacement {
                set_raw(&pool, &probe_key, Some(raw)).await;
            }
            SessionPresence::Missing
        }
    })
    .await;
    deleted.sort();
    assert_eq!(deleted, [key("b-retired")]);
    let mut probed = probed.lock().unwrap().clone();
    probed.sort();
    let mut expected: Vec<_> = ["b-retired"].into_iter().chain(changed).map(key).collect();
    expected.sort();
    assert_eq!(
        probed, expected,
        "only rows with an exact retired record reach the cleanup witness"
    );
    let mut kept: Vec<_> = KEPT
        .into_iter()
        .chain(["traced"])
        .chain(changed)
        .map(key)
        .collect();
    kept.sort();
    assert_eq!(remaining_keys(&pool).await, kept);
    pool.close().await;
    db.drop().await;
    drop(runtime);
}

#[tokio::test]
async fn canonical_identity_foreign_handoff_insufficient_evidence_stays_divergent_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = test_db.migrate().await;
    let channel = "1111111111111111412";
    let live = "claude/discord_0123456789abcdef/mac-book:AgentDesk-claude-current";
    for (status, old_host, old_tmux, live_status) in [
        ("idle", "mac-mini", "old", "idle"),
        ("idle", "mac-book", "old", "idle"),
        ("disconnected", "MAC-BOOK", "current", "idle"),
        ("disconnected", "MAC-BOOK.local", "current", "idle"),
        ("disconnected", "mac-mini", "old", "disconnected"),
    ] {
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
        let old = format!("claude/discord_0123456789abcdef/{old_host}:AgentDesk-claude-{old_tmux}");
        let mut old_params = params(&old, channel);
        old_params.status = status;
        upsert_hook_session_with_identity_pg(&pool, old_params, Some(identity(channel)))
            .await
            .unwrap();
        let mut live_params = params(live, channel);
        live_params.status = live_status;
        crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(
            &pool,
            live_params,
        )
        .await
        .unwrap();
        let before: Vec<Value> =
            sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        let read =
            crate::db::dispatched_session_canonical_identity::resolve_session_key_with_identity_pg(
                &pool,
                live,
                Some("claude"),
                Some(identity(channel)),
            )
            .await
            .unwrap_err();
        assert_eq!(
            read.conflict_kind(),
            Some(SessionIdentityConflictKind::EvidenceDivergence),
            "{status}/{old_host}/{old_tmux}/{live_status}"
        );
        if live_status == "idle" {
            let nameless =
                crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                    &pool,
                    None,
                    Some("claude"),
                    Some(identity(channel)),
                )
                .await
                .unwrap_err();
            assert_eq!(
                nameless.conflict_kind(),
                Some(SessionIdentityConflictKind::EvidenceDivergence)
            );
        }
        let hook = upsert_hook_session_with_identity_pg(
            &pool,
            params(live, channel),
            Some(identity(channel)),
        )
        .await
        .unwrap_err();
        assert_eq!(
            hook.conflict_kind(),
            Some(SessionIdentityConflictKind::EvidenceDivergence)
        );
        let after: Vec<Value> =
            sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(before, after, "refusal rolls back every column");
    }
    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_foreign_handoff_resolver_and_hook_converge_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = test_db.migrate().await;
    let channel = "1111111111111111412";
    let old = "claude/discord_0123456789abcdef/mac-mini:AgentDesk-claude-current";
    let live = "claude/discord_0123456789abcdef/mac-book:AgentDesk-claude-current";
    for entry in 0..4 {
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
        let mut old_params = params(old, channel);
        old_params.status = "disconnected";
        upsert_hook_session_with_identity_pg(&pool, old_params, Some(identity(channel)))
            .await
            .unwrap();
        crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(
            &pool,
            params(live, channel),
        )
        .await
        .unwrap();
        let before = actor_pin_session_snapshot(&pool, old).await;
        if entry == 2 {
            let live_before = actor_pin_session_snapshot(&pool, live).await;
            let error = crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                &pool,
                Some(old),
                Some("claude"),
                Some(identity(channel)),
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.conflict_kind(),
                Some(SessionIdentityConflictKind::EvidenceDivergence)
            );
            assert_eq!(actor_pin_session_snapshot(&pool, old).await, before);
            assert_eq!(actor_pin_session_snapshot(&pool, live).await, live_before);
        }
        if entry == 0 {
            upsert_hook_session_with_identity_pg(
                &pool,
                params(live, channel),
                Some(identity(channel)),
            )
            .await
            .unwrap();
        } else if entry == 3 {
            let (read, hook) = tokio::join!(
                crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                    &pool,
                    Some(live),
                    Some("claude"),
                    Some(identity(channel))
                ),
                upsert_hook_session_with_identity_pg(
                    &pool,
                    params(live, channel),
                    Some(identity(channel))
                ),
            );
            assert_eq!(read.unwrap().unwrap().1, live);
            assert_eq!(hook.unwrap().session_key, live);
        } else {
            let key = (entry == 1).then_some(live);
            let (_, resolved) =
                crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                    &pool,
                    key,
                    Some("claude"),
                    Some(identity(channel)),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(resolved, live);
        }
        let again = crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
            &pool,
            None,
            Some("claude"),
            Some(identity(channel)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(again.1, live);
        let mut expected_old = before;
        expected_old["identity_kind"] = Value::Null;
        expected_old["discord_token_hash"] = Value::Null;
        assert_eq!(actor_pin_session_snapshot(&pool, old).await, expected_old);
        let current = actor_pin_session_snapshot(&pool, live).await;
        assert_eq!(current["identity_kind"], "discord_channel");
        assert_eq!(
            current["discord_token_hash"],
            identity(channel).discord_token_hash
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
    }
    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_same_host_rename_handoff_converges_and_refuses_revival_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = test_db.migrate().await;
    let channel = "1111111111111111413";
    let old = "claude/discord_0123456789abcdef/MacBook-Pro-14:AgentDesk-claude-최고의셰프";
    let live = "claude/discord_0123456789abcdef/MacBook-Pro-14:AgentDesk-claude-최고의셰프-cc";
    for named_read in [false, true] {
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
        let mut old_params = params(old, channel);
        old_params.status = "disconnected";
        upsert_hook_session_with_identity_pg(&pool, old_params, Some(identity(channel)))
            .await
            .unwrap();
        crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(
            &pool,
            params(live, channel),
        )
        .await
        .unwrap();
        let before = actor_pin_session_snapshot(&pool, old).await;
        if named_read {
            let resolved = crate::db::dispatched_session_canonical_identity::resolve_session_key_with_identity_pg(
                &pool,
                live,
                Some("claude"),
                Some(identity(channel)),
            )
            .await
            .unwrap();
            assert_eq!(resolved.as_deref(), Some(live));
        } else {
            let hook = upsert_hook_session_with_identity_pg(
                &pool,
                params(live, channel),
                Some(identity(channel)),
            )
            .await
            .unwrap();
            assert_eq!((hook.inserted, hook.session_key.as_str()), (false, live));
        }
        let mut expected_old = before;
        expected_old["identity_kind"] = Value::Null;
        expected_old["discord_token_hash"] = Value::Null;
        assert_eq!(actor_pin_session_snapshot(&pool, old).await, expected_old);
        let converged = actor_pin_session_snapshot(&pool, live).await;
        assert_eq!(converged["identity_kind"], "discord_channel");

        let mut revived = params(old, channel);
        revived.status = "working";
        let error = upsert_hook_session_with_identity_pg(&pool, revived, Some(identity(channel)))
            .await
            .unwrap_err();
        assert_eq!(
            error.conflict_kind(),
            Some(SessionIdentityConflictKind::EvidenceDivergence)
        );
        assert_eq!(actor_pin_session_snapshot(&pool, old).await, expected_old);
        assert_eq!(actor_pin_session_snapshot(&pool, live).await, converged);
    }
    test_db.drop().await;
}

async fn wait_for_two_active_identity_transactions(mut sample: impl AsyncFnMut() -> i64) {
    loop {
        if sample().await == 2 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn assert_concurrent_identity_promotion(
    control_pool: &PgPool,
    race_pool: &PgPool,
    live: &str,
    channel: &str,
    original_id: i64,
) {
    let mut delayed = [1, 2].into_iter();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        wait_for_two_active_identity_transactions(async || delayed.next().unwrap()),
    )
    .await
    .expect("delayed activity publication must be retried");
    assert!(delayed.next().is_none());
    let mut samples = 0;
    let stalled = tokio::time::timeout(
        std::time::Duration::from_millis(60),
        wait_for_two_active_identity_transactions(async || {
            samples += 1;
            1
        }),
    )
    .await;
    assert!(stalled.is_err(), "one active transaction must time out");
    assert!(samples > 0);
    eprintln!("IDENTITY_ACTIVITY_SAMPLES delayed=[1, 2] stalled=timeout samples={samples}");
    let backend_pids = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut first = race_pool.begin().await.unwrap();
        let mut second = race_pool.begin().await.unwrap();
        let mut pids = Vec::new();
        for tx in [&mut first, &mut second] {
            pids.push(
                sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
                    .fetch_one(&mut **tx)
                    .await
                    .unwrap(),
            );
        }
        assert_ne!(pids[0], pids[1], "race needs two independent backends");
        first.commit().await.unwrap();
        second.commit().await.unwrap();
        pids.sort_unstable();
        pids
    })
    .await
    .expect("race pool must admit two simultaneous transactions");
    let mut barrier = control_pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
        .bind(crate::db::dispatched_session_canonical_identity::advisory_lock_namespace_for_test())
        .bind(format!("identity:discord_channel:claude:{TOKEN}:{channel}"))
        .execute(&mut *barrier)
        .await
        .unwrap();
    let overlap = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let waiting: Vec<(i32, String)> = sqlx::query_as(
                    "SELECT waiting.pid, waiting.virtualtransaction
                     FROM pg_locks waiting JOIN pg_locks held
                       ON waiting.locktype = held.locktype
                       AND waiting.database IS NOT DISTINCT FROM held.database
                       AND waiting.classid = held.classid AND waiting.objid = held.objid
                       AND waiting.objsubid = held.objsubid
                     WHERE held.pid = pg_backend_pid() AND held.locktype = 'advisory'
                       AND held.granted AND NOT waiting.granted
                       AND waiting.pid = ANY($1) AND waiting.virtualtransaction IS NOT NULL
                     ORDER BY waiting.pid",
                )
                .bind(&backend_pids)
                .fetch_all(&mut *barrier)
                .await
                .unwrap();
                if waiting.iter().map(|row| row.0).collect::<Vec<_>>() == backend_pids {
                    assert_ne!(waiting[0].1, waiting[1].1);
                    wait_for_two_active_identity_transactions(async || {
                        sqlx::query("SELECT pg_stat_clear_snapshot()")
                            .execute(&mut *barrier)
                            .await
                            .unwrap();
                        sqlx::query_scalar(
                            "SELECT count(*) FROM pg_stat_activity WHERE pid = ANY($1)
                             AND xact_start IS NOT NULL AND state = 'active'
                             AND wait_event_type = 'Lock'",
                        )
                        .bind(&backend_pids)
                        .fetch_one(&mut *barrier)
                        .await
                        .unwrap()
                    })
                    .await;
                    eprintln!("CANONICAL_IDENTITY_RACE waiting={waiting:?}");
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("tuple read and named hook must both wait on the identity fence");
        barrier.rollback().await.unwrap();
    };
    let work = async {
        tokio::join!(
            crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                race_pool,
                None,
                Some("claude"),
                Some(identity(channel))
            ),
            upsert_hook_session_with_identity_pg(
                race_pool,
                params(live, channel),
                Some(identity(channel))
            ),
        )
    };
    let ((read, hook), ()) = tokio::join!(work, overlap);
    assert_eq!(read.unwrap().unwrap(), (original_id, live.to_owned()));
    let hook = hook.unwrap();
    assert!(!hook.inserted);
    assert_eq!(hook.session_key, live);
}

#[tokio::test]
async fn canonical_identity_missing_owner_promotes_operational_row_and_refuses_ambiguity_pg() {
    let Some(db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = db.migrate().await;
    let channel = "1111111111111111412";
    let old = "claude/discord_0123456789abcdef/mac-mini:AgentDesk-claude-missing";
    let live = "claude/discord_0123456789abcdef/mac-book:AgentDesk-claude-missing";
    let alias = "claude/discord_0123456789abcdef/mac-mini:AgentDesk-claude-missing-alias";
    for entry in 0..5 {
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
        let mut stale = params(old, channel);
        stale.status = "disconnected";
        crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(
            &pool, stale,
        )
        .await
        .unwrap();
        crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(
            &pool,
            params(live, channel),
        )
        .await
        .unwrap();
        if entry == 4 {
            crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(
                &pool,
                params(alias, channel),
            )
            .await
            .unwrap();
        } else if entry == 1 {
            sqlx::query("INSERT INTO session_key_aliases (session_key, session_id) SELECT $1, id FROM sessions WHERE session_key = $2")
                .bind(alias).bind(old).execute(&pool).await.unwrap();
        }
        let before: Vec<Value> =
            sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        if entry == 4 {
            for key in [Some(live), None] {
                let error =
                    crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                        &pool,
                        key,
                        Some("claude"),
                        Some(identity(channel)),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    error.conflict_kind(),
                    Some(SessionIdentityConflictKind::EvidenceDivergence)
                );
            }
            let error = upsert_hook_session_with_identity_pg(
                &pool,
                params(live, channel),
                Some(identity(channel)),
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.conflict_kind(),
                Some(SessionIdentityConflictKind::EvidenceDivergence)
            );
            let after: Vec<Value> =
                sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(after, before);
            continue;
        }
        if entry == 1 {
            for key in [old, alias] {
                let error =
                    crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                        &pool,
                        Some(key),
                        Some("claude"),
                        Some(identity(channel)),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    error.conflict_kind(),
                    Some(SessionIdentityConflictKind::EvidenceDivergence)
                );
                let error = upsert_hook_session_with_identity_pg(
                    &pool,
                    params(key, channel),
                    Some(identity(channel)),
                )
                .await
                .unwrap_err();
                assert_eq!(
                    error.conflict_kind(),
                    Some(SessionIdentityConflictKind::EvidenceDivergence)
                );
                let after: Vec<Value> =
                    sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                        .fetch_all(&pool)
                        .await
                        .unwrap();
                assert_eq!(
                    after, before,
                    "late exact/alias conflict rolls back promotion"
                );
            }
        }
        if entry == 0 {
            let outcome = upsert_hook_session_with_identity_pg(
                &pool,
                params(live, channel),
                Some(identity(channel)),
            )
            .await
            .unwrap();
            assert_eq!(outcome.session_key, live);
        } else if entry == 3 {
            let race_pool =
                crate::db::postgres::connect_test_pool_with_max_connections_and_migrate(
                    &db.database_url,
                    "canonical identity read hook race",
                    2,
                )
                .await
                .expect("connect two-backend identity race pool");
            Box::pin(assert_concurrent_identity_promotion(
                &pool,
                &race_pool,
                live,
                channel,
                before[1]["id"].as_i64().unwrap(),
            ))
            .await;
            race_pool.close().await;
        } else {
            let key = (entry == 1).then_some(live);
            let resolved =
                crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                    &pool,
                    key,
                    Some("claude"),
                    Some(identity(channel)),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(resolved.1, live);
        }
        let again = crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
            &pool,
            None,
            Some("claude"),
            Some(identity(channel)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(again.1, live);
        let after: Vec<Value> =
            sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        let mut expected = before;
        expected[1]["identity_kind"] = json!("discord_channel");
        expected[1]["discord_token_hash"] = json!(TOKEN);
        if entry == 0 || entry == 3 {
            expected[1]["last_heartbeat"] = after[1]["last_heartbeat"].clone();
        }
        assert_eq!(after, expected, "promotion preserves every other column");
    }
    sqlx::query("DELETE FROM sessions")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
            &pool,
            None,
            Some("claude"),
            Some(identity(channel))
        )
        .await
        .unwrap()
        .is_none()
    );
    let mut stale = params(old, channel);
    stale.status = "disconnected";
    crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(&pool, stale)
        .await
        .unwrap();
    let before = actor_pin_session_snapshot(&pool, old).await;
    assert!(
        crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
            &pool,
            None,
            Some("claude"),
            Some(identity(channel))
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(actor_pin_session_snapshot(&pool, old).await, before);
    db.drop().await;
}

#[tokio::test]
async fn canonical_identity_hosted_handoff_preserves_both_rows_pg() {
    let Some(db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = db.migrate().await;
    let channel = "1111111111111111412";
    let old = "claude/discord_0123456789abcdef/mac-mini:AgentDesk-claude-hosted-handoff";
    let live = "claude/discord_0123456789abcdef/mac-book:AgentDesk-claude-hosted-handoff";
    for on_old in [true, false] {
        for raw in [
            wire(&record(&owner(channel), "handoff", HostedState::Pending)),
            wire(&record(&owner(channel), "handoff", HostedState::Bound)),
            wire(&record(&owner(channel), "handoff", HostedState::Retired)),
            future_schema(&owner(channel)),
            Value::Null,
        ] {
            sqlx::query("DELETE FROM sessions")
                .execute(&pool)
                .await
                .unwrap();
            let mut stale = params(old, channel);
            stale.status = "disconnected";
            upsert_hook_session_with_identity_pg(&pool, stale, Some(identity(channel)))
                .await
                .unwrap();
            crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg(
                &pool,
                params(live, channel),
            )
            .await
            .unwrap();
            set_raw(&pool, if on_old { old } else { live }, Some(raw)).await;
            let before: Vec<Value> =
                sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            let old_lookup =
                load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(old)).await;
            let live_lookup =
                load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(live)).await;
            for key in [Some(live), None] {
                let error =
                    crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                        &pool,
                        key,
                        Some("claude"),
                        Some(identity(channel)),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    error.conflict_kind(),
                    Some(SessionIdentityConflictKind::EvidenceDivergence)
                );
            }
            let error = upsert_hook_session_with_identity_pg(
                &pool,
                params(live, channel),
                Some(identity(channel)),
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.conflict_kind(),
                Some(SessionIdentityConflictKind::EvidenceDivergence)
            );
            let after: Vec<Value> =
                sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            assert_eq!(
                after, before,
                "non-NULL hosted evidence must stay unchanged"
            );
            assert_eq!(
                load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(old)).await,
                old_lookup
            );
            assert_eq!(
                load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(live)).await,
                live_lookup
            );
        }
    }
    db.drop().await;
}

#[tokio::test]
async fn hosted_execution_cleanup_deletes_owned_retired_rows_with_non_tmux_markers_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (site_index, site) in ["explicit", "gc"].into_iter().enumerate() {
        let mut keys = Vec::new();
        for (index, marker) in ["herdr_core", "process", "unknown", "unreadable"]
            .into_iter()
            .enumerate()
        {
            let name = format!("AgentDesk-claude-retired-{site}-{marker}");
            let key = format!("test-host:{name}");
            let channel = format!("431{site_index}{index}");
            insert_session(&pool, &key, "disconnected", Some(&channel)).await;
            set_identity(&pool, &key, &channel).await;
            set_raw(
                &pool,
                &key,
                Some(wire(&record(
                    &owner(&channel),
                    "retired",
                    HostedState::Retired,
                ))),
            )
            .await;
            let path = session_host::session_temp_path(&name, "host_kind");
            if marker == "unreadable" {
                std::fs::create_dir(path).unwrap();
            } else {
                std::fs::write(path, marker).unwrap();
            }
            keys.push(key);
        }
        match site {
            "explicit" => {
                for key in &keys {
                    assert_eq!(
                        delete_session_by_key_pg(&pool, key).await.unwrap().deleted,
                        1
                    );
                }
            }
            _ => {
                let deleted = gc_stale_thread_sessions_with_probe_pg(&pool, |_| async {
                    SessionPresence::Missing
                })
                .await;
                assert_eq!(deleted.len(), 4);
            }
        }
        assert!(remaining_keys(&pool).await.is_empty(), "{site}");
    }
    pool.close().await;
    db.drop().await;
    drop(runtime);
}

#[tokio::test]
async fn hosted_execution_cleanup_rechecks_candidate_snapshots_before_apply_pg() {
    use crate::db::dispatched_sessions::apply_session_delete_pg;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let key = "snapshot-explicit";
    insert_session(&pool, key, "idle", None).await;
    set_identity(&pool, key, "434").await;
    set_raw(
        &pool,
        key,
        Some(wire(&record(&owner("434"), "old", HostedState::Retired))),
    )
    .await;
    let candidate = load_session_delete_candidate_pg(&pool, key)
        .await
        .unwrap()
        .unwrap();
    assert!(candidate.record_deletable());
    set_raw(&pool, key, Some(wire(&pending(&owner("434"), "new")))).await;
    let result = apply_session_delete_pg(&pool, key, Some(&candidate)).await;
    assert!(result.is_err_and(|error| error.contains("changed after its hosted execution check")));
    assert_eq!(remaining_keys(&pool).await, [key]);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn exact_host_end_ignores_stale_turn_metadata_but_keeps_another_dispatch_pg() {
    let Some(db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = db.migrate().await;
    let (key, channel) = ("claude/k06-end-occupancy", "436");
    let id = insert_session(&pool, key, "turn_active", None).await;
    set_identity(&pool, key, channel).await;
    let owner = owner(channel);
    let bound = record(&owner, "ended-execution", HostedState::Bound);
    let retired = record(&owner, "ended-execution", HostedState::Retired);
    for (turn, dispatch, exact_end, closes) in [
        (None, Some("ended-dispatch"), true, true),
        (Some("ended-turn"), None, true, true),
        (None, None, true, true),
        (Some("prior-turn"), Some("ended-dispatch"), true, true),
        (Some("prior-turn"), None, true, true),
        (Some("ended-turn"), Some("other-dispatch"), true, false),
        (None, None, false, false),
    ] {
        for already_retired in [false, true] {
            set_raw(
                &pool,
                key,
                Some(wire(if already_retired { &retired } else { &bound })),
            )
            .await;
            sqlx::query("UPDATE sessions SET status = 'turn_active', active_turn_nonce = $2, active_dispatch_id = $3 WHERE id = $1")
                .bind(id).bind(turn).bind(dispatch).execute(&pool).await.unwrap();
            let dispatch_ended = dispatch.map(|_| "ended-dispatch");
            if already_retired {
                if !exact_end {
                    continue;
                }
                assert_eq!(
                    http_force::disconnect_retired_pg(&pool, id, &retired, dispatch_ended, true)
                        .await,
                    Ok(closes)
                );
            } else {
                let observed = observe(&pool, key).await;
                assert_eq!(
                    retire_turn_pg(
                        &pool,
                        &observed,
                        &owner,
                        "ended-execution",
                        exact_end.then_some(dispatch_ended)
                    )
                    .await,
                    Ok(HostedCasOutcome::Written)
                );
            }
            let stored: (String, Option<String>, Option<String>) = sqlx::query_as(
                "SELECT status, active_dispatch_id, active_turn_nonce FROM sessions WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            let expected = if closes {
                ("disconnected", None)
            } else {
                ("turn_active", dispatch)
            };
            assert_eq!(
                (stored.0.as_str(), stored.1.as_deref(), stored.2.as_deref()),
                (expected.0, expected.1, turn),
                "{already_retired} {turn:?} {dispatch:?} {exact_end}"
            );
        }
    }
    set_raw(&pool, key, Some(wire(&bound))).await;
    let replay = crate::db::replay_disposition::tests::receipt_on(
        &pool,
        channel,
        "claude",
        &["9090"],
        "withheld",
    )
    .await
    .unwrap();
    sqlx::query("UPDATE sessions SET current_replay_receipt_id = $2 WHERE id = $1")
        .bind(id)
        .bind(replay)
        .execute(&pool)
        .await
        .unwrap();
    let observed = observe(&pool, key).await;
    assert_eq!(
        retire_turn_pg(&pool, &observed, &owner, "ended-execution", Some(None)).await,
        Ok(HostedCasOutcome::Written)
    );
    assert_eq!(
        http_force::disconnect_retired_pg(&pool, id, &retired, None, true).await,
        Ok(false)
    );
    let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "turn_active");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn terminal_hook_disconnects_a_session_retired_mid_turn_pg() {
    use crate::db::dispatched_session_canonical_identity::upsert_hook_session_terminal_pg;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (id, status) in [(437, "idle"), (438, "awaiting_bg")] {
        let key = &format!("claude/{TOKEN}/test-node:AgentDesk-claude-exit-{id}");
        let owner = owner(&id.to_string());
        let bound = record(&owner, "n1", HostedState::Bound);
        test_support::seed_session_row_keyed(&pool, key, id, Some(wire(&bound))).await;
        let channel = &owner.channel_id;
        let row = || actor_pin_session_snapshot(&pool, key);
        let mut start = params(key, channel);
        start.status = "turn_active";
        start.turn_start_nonce = Some("t1");
        upsert_hook_session_with_identity_pg(&pool, start, Some(identity(channel)))
            .await
            .unwrap();
        let seen = observe(&pool, key).await;
        assert_eq!(
            retire_pg(&pool, &seen, &owner, "n1").await,
            Ok(HostedCasOutcome::Written)
        );
        assert_eq!(row().await["status"], "turn_active");
        let end = HookSessionUpsert {
            status,
            ..params(key, channel)
        };
        upsert_hook_session_terminal_pg(&pool, end, Some(identity(channel)), "t1")
            .await
            .unwrap();
        assert_eq!(row().await["status"], "disconnected", "{status}");
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn retired_row_refuses_late_active_hooks_until_a_new_turn_pg() {
    let Some(db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = db.migrate().await;
    let (key, channel) = ("claude/retired-revival", "435");
    let id = insert_session(&pool, key, "turn_active", None).await;
    let retired = record(&owner(channel), "n1", HostedState::Retired);
    set_raw(&pool, key, Some(wire(&retired))).await;
    let nonce = sqlx::query("UPDATE sessions SET active_turn_nonce = 't1' WHERE id = $1");
    nonce.bind(id).execute(&pool).await.unwrap();
    let ended = http_force::disconnect_retired_pg(&pool, id, &retired, None, true).await;
    assert_eq!(ended, Ok(true));
    for (turn, info, expected) in [
        (None, "beat", "disconnected/"),
        (Some("t1"), "same", "disconnected/"),
        (Some("t2"), "new", "turn_active/new"),
        (None, "beat", "turn_active/beat"),
        (None, "idle", "disconnected/idle"),
        (None, "pending", "turn_active/pending"),
    ] {
        if info == "pending" {
            set_raw(&pool, key, Some(wire(&pending(&owner(channel), "n2")))).await;
        }
        let mut p = params(key, channel);
        p.status = if info == "idle" {
            "idle"
        } else {
            "turn_active"
        };
        (p.turn_start_nonce, p.session_info) = (turn, Some(info));
        let upsert = upsert_hook_session_with_identity_pg(&pool, p, None);
        upsert.await.unwrap();
        let read = "SELECT status || '/' || COALESCE(session_info, '') FROM sessions WHERE id = $1";
        let row = sqlx::query_scalar::<_, String>(read).bind(id);
        assert_eq!(
            row.fetch_one(&pool).await.unwrap(),
            expected,
            "{turn:?} {info}"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn hosted_execution_channel_batch_matches_every_single_lookup_pg() {
    use crate::db::dispatched_session_canonical_identity::upsert_legacy_hook_session_pg;
    use SessionIdentityConflictKind::{EvidenceDivergence, OwnershipMismatch};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = |n: u64| 1_111_111_111_111_117_000 + n;
    let key = |host: &str, n: u64| format!("claude/{TOKEN}/{host}:AgentDesk-claude-batch-{n}");
    let raw = |n: u64, state| wire(&record(&owner(&channel(n).to_string()), "n-batch", state));
    let legacy = async |host: &str, n: u64, status: &'static str| {
        let (key, id) = (key(host, n), channel(n).to_string());
        let mut row = params(&key, &id);
        row.status = status;
        upsert_legacy_hook_session_pg(&pool, row).await.unwrap();
    };
    let canonical = async |n: u64, status: &'static str, raw: Option<Value>| {
        let (key, id) = (key("mac-mini", n), channel(n).to_string());
        let mut row = params(&key, &id);
        row.status = status;
        upsert_hook_session_with_identity_pg(&pool, row, Some(identity(&id)))
            .await
            .unwrap();
        set_raw(&pool, &key, raw).await;
    };
    canonical(2, "idle", None).await;
    canonical(3, "idle", Some(raw(3, HostedState::Bound))).await;
    canonical(4, "disconnected", Some(raw(4, HostedState::Retired))).await;
    canonical(
        5,
        "idle",
        Some(wire(&record(&owner_other(), "n-batch", HostedState::Bound))),
    )
    .await;
    canonical(
        6,
        "idle",
        Some(future_schema(&owner(&channel(6).to_string()))),
    )
    .await;
    legacy("mac-mini", 7, "idle").await;
    legacy("mac-book", 7, "idle").await;
    legacy("mac-book", 8, "idle").await;
    canonical(9, "disconnected", None).await;
    legacy("mac-book", 9, "idle").await;
    canonical(10, "idle", None).await;
    legacy("mac-book", 10, "idle").await;
    canonical(11, "disconnected", Some(raw(11, HostedState::Retired))).await;
    legacy("mac-book", 11, "idle").await;
    legacy("mac-book", 12, "disconnected").await;
    canonical(13, "disconnected", None).await;
    legacy("mac-mini.local", 13, "idle").await;

    let rows = async || -> Vec<Value> {
        sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let before = rows().await;
    let channels: Vec<u64> = (1..=13).map(channel).collect();
    let batch = load_channel_hosted_executions_pg(&pool, "claude", TOKEN, &channels).await;
    assert_eq!(rows().await, before);
    assert_eq!(batch.len(), channels.len());
    for n in 1..=13 {
        let id = channel(n).to_string();
        let single = HostedLookupKey::Canonical {
            provider: "claude",
            identity: identity(&id),
        };
        let lookup = &batch[&channel(n)];
        assert_eq!(
            lookup,
            &load_hosted_execution_pg(&pool, single).await,
            "{n}"
        );
        let expected = match n {
            1 | 12 => matches!(lookup, HostedLookup::Missing),
            5 => *lookup == HostedLookup::Conflict(OwnershipMismatch),
            7 | 10 | 11 | 13 => *lookup == HostedLookup::Conflict(EvidenceDivergence),
            _ => matches!(lookup, HostedLookup::Found(_)),
        };
        assert!(expected, "{n}: {lookup:?}");
    }
    pool.close().await;
    let failed = load_channel_hosted_executions_pg(&pool, "claude", TOKEN, &channels).await;
    assert_eq!(failed.len(), channels.len());
    assert!(
        failed
            .values()
            .all(|lookup| matches!(lookup, HostedLookup::Unknown(_)))
    );
    db.drop().await;
}

#[tokio::test]
async fn i8468_canonical_tuple_without_key_does_not_scan_aliases_pg() {
    use crate::db::test_postgres_db::relation_scans;
    let db = CanonicalIdentityPgDatabase::create().await.unwrap();
    let pool = crate::db::postgres::connect_test_pool_with_max_connections_and_migrate(
        &db.database_url,
        "canonical identity pg",
        1,
    )
    .await
    .unwrap();
    let key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-canonical";
    let channel = "1111111111111111411";
    upsert_hook_session_with_identity_pg(&pool, params(key, channel), Some(identity(channel)))
        .await
        .unwrap();
    sqlx::query("ANALYZE session_key_aliases")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("SET plan_cache_mode = force_generic_plan")
        .execute(&pool)
        .await
        .unwrap();
    let before = relation_scans(&pool, ["session_key_aliases"]).await;
    let canonical = crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
        &pool,
        None,
        Some("claude"),
        Some(identity(channel)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(canonical.1, key);
    assert_eq!(relation_scans(&pool, ["session_key_aliases"]).await, before);

    let alias = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-canonical";
    sqlx::query("INSERT INTO session_key_aliases (session_key,session_id) VALUES ($1,$2)")
        .bind(alias)
        .bind(canonical.0)
        .execute(&pool)
        .await
        .unwrap();
    let via_alias = crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
        &pool,
        Some(alias),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(via_alias, Some(canonical));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_late_heartbeat_never_reopens_a_retired_inactive_row_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = test_db.migrate().await;
    for (state, status, after) in [
        (Some("retired"), "disconnected", "disconnected"),
        (Some("retired"), "idle", "idle"),
        (Some("retired"), "awaiting_bg", "awaiting_bg"),
        (Some("retired"), "awaiting_user", "awaiting_user"),
        (Some("retired"), "turn_active", "turn_active"),
        (Some("pending"), "idle", "turn_active"),
        (None, "idle", "turn_active"),
    ] {
        let key = format!("claude/tool-{}-{status}", state.unwrap_or("legacy"));
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, active_turn_nonce)
             VALUES ($1, 'claude', $2, 'ordering-turn')",
        )
        .bind(&key)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
        set_raw(&pool, &key, state.map(|state| json!({ "state": state }))).await;
        let heartbeat = HookSessionUpsert {
            instance_id: None,
            status: "turn_active",
            channel_id: None,
            ..params(&key, "")
        };
        upsert_hook_session_with_identity_pg(&pool, heartbeat, None)
            .await
            .unwrap();
        let actual: String =
            sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
                .bind(&key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(actual, after, "{key}");
    }
    pool.close().await;
    test_db.drop().await;
}
