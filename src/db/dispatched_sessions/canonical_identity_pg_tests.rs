use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, HookSessionActorPin, SessionIdentityConflictKind,
    SessionIdentityKind, capture_hook_session_actor_pin_pg, upsert_hook_session_with_actor_pin_pg,
    upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::dispatched_sessions::hosted_execution::test_support::{
    TOKEN, expected, future_schema, owner, pending, record, wire,
};
use crate::db::dispatched_sessions::hosted_execution::*;
use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_with_probe_pg;
use crate::services::dispatched_sessions::hosted_cleanup::{
    cleanup_disconnected_sessions_pg, delete_session_by_key_pg,
};
use crate::services::platform::tmux::SessionPresence;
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
        active_dispatch_id: None,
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
async fn canonical_identity_actor_pin_missing_insert_and_retry_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = test_db.migrate().await;
    let key = "claude/actor-pin-missing";
    let pin = capture_hook_session_actor_pin_pg(&pool, key).await.unwrap();
    assert_eq!(pin, HookSessionActorPin::Missing);
    assert!(!pin.active_for_other_actor(Some("actor-a")));
    for nonce in [None, Some(" \t")] {
        let mut invalid = params(key, "101");
        invalid.turn_start_nonce = nonce;
        assert_eq!(
            upsert_hook_session_with_actor_pin_pg(&pool, invalid, &pin)
                .await
                .unwrap_err()
                .conflict_kind(),
            Some(SessionIdentityConflictKind::OwnershipMismatch),
        );
        assert_eq!(
            capture_hook_session_actor_pin_pg(&pool, key).await.unwrap(),
            pin
        );
    }
    let mut actor = params(key, "101");
    actor.status = "turn_active";
    actor.turn_start_nonce = Some("actor-a");
    let committed = upsert_hook_session_with_actor_pin_pg(&pool, actor, &pin)
        .await
        .unwrap();
    assert!(!committed.active_for_other_actor(Some("actor-a")));
    assert!(committed.active_for_other_actor(Some("actor-b")));
    assert!(committed.active_for_other_actor(None));
    assert_eq!(
        committed,
        capture_hook_session_actor_pin_pg(&pool, key).await.unwrap()
    );
    let row = actor_pin_session_snapshot(&pool, key).await;
    assert_eq!(row["status"], "turn_active");
    assert_eq!(row["active_turn_nonce"], "actor-a");
    assert!(row["dispatched_origin_turn_nonce"].is_null());
    let mut retry = params(key, "101");
    retry.status = "turn_active";
    retry.turn_start_nonce = Some("actor-a");
    assert_eq!(
        upsert_hook_session_with_actor_pin_pg(&pool, retry, &committed)
            .await
            .unwrap(),
        committed,
    );
    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_actor_pin_rejects_successor_nonce_and_row_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = test_db.migrate().await;
    let key = "claude/actor-pin-successor";
    let mut predecessor = params(key, "103");
    predecessor.turn_start_nonce = Some("observed-actor");
    upsert_hook_session_with_identity_pg(&pool, predecessor, None)
        .await
        .unwrap();
    let pin = capture_hook_session_actor_pin_pg(&pool, key).await.unwrap();
    // A status-only race also rejects; a successor's later idle state is no bypass.
    for (status, nonce) in [
        ("turn_active", "observed-actor"),
        ("turn_active", "actor-b"),
        ("idle", "actor-b"),
    ] {
        let mut successor = params(key, "103");
        successor.status = status;
        successor.turn_start_nonce = Some(nonce);
        successor.dispatched_origin = true;
        successor.model = Some("successor-model");
        upsert_hook_session_with_identity_pg(&pool, successor, None)
            .await
            .unwrap();
        let before = actor_pin_session_snapshot(&pool, key).await;
        assert_eq!(before["active_turn_nonce"], nonce);
        assert_eq!(before["dispatched_origin_turn_nonce"], nonce);
        let mut stale_actor = params(key, "103");
        stale_actor.status = "turn_active";
        stale_actor.turn_start_nonce = Some("actor-a");
        assert_eq!(
            upsert_hook_session_with_actor_pin_pg(&pool, stale_actor, &pin)
                .await
                .unwrap_err()
                .conflict_kind(),
            Some(SessionIdentityConflictKind::OwnershipMismatch)
        );
        assert_eq!(actor_pin_session_snapshot(&pool, key).await, before);
    }
    sqlx::query("DELETE FROM sessions WHERE session_key = $1")
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    let mut replacement = params(key, "103");
    replacement.turn_start_nonce = Some("observed-actor");
    upsert_hook_session_with_identity_pg(&pool, replacement, None)
        .await
        .unwrap();
    let before = actor_pin_session_snapshot(&pool, key).await;
    let mut stale_actor = params(key, "103");
    stale_actor.turn_start_nonce = Some("actor-a");
    assert_eq!(
        upsert_hook_session_with_actor_pin_pg(&pool, stale_actor, &pin)
            .await
            .unwrap_err()
            .conflict_kind(),
        Some(SessionIdentityConflictKind::OwnershipMismatch)
    );
    assert_eq!(
        actor_pin_session_snapshot(&pool, key).await,
        before,
        "same nonce on a replacement row is foreign"
    );
    test_db.drop().await;
}

#[tokio::test]
async fn canonical_identity_promotes_unique_operational_legacy_row_among_stale_shells_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let channel_id = "1480015244062490888";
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
async fn canonical_identity_old_alias_hook_updates_one_row_without_duplicate_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        eprintln!("skipping canonical identity pg test: postgres unavailable");
        return;
    };
    let pool = test_db.migrate().await;
    let primary_key = "claude/discord_0123456789abcdef/host-a:AgentDesk-claude-mixed-version";
    let alias_key = "claude/discord_0123456789abcdef/host-b:AgentDesk-claude-mixed-version";
    let channel_id = "1479671301387059202";

    upsert_hook_session_with_identity_pg(
        &pool,
        params(primary_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("seed canonical owner");
    upsert_hook_session_with_identity_pg(
        &pool,
        params(alias_key, channel_id),
        Some(identity(channel_id)),
    )
    .await
    .expect("preserve alternate locator alias");

    let outcome = upsert_hook_session_with_identity_pg(
        &pool,
        HookSessionUpsert {
            status: "awaiting_user",
            ..params(alias_key, channel_id)
        },
        None,
    )
    .await
    .expect("old binary alias hook resolves existing row");
    assert!(!outcome.inserted);
    assert_eq!(outcome.session_key, primary_key);

    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions
         WHERE session_key IN ($1, $2)",
    )
    .bind(primary_key)
    .bind(alias_key)
    .fetch_one(&pool)
    .await
    .expect("count mixed-version rows");
    assert_eq!(rows, 1);
    let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
        .bind(primary_key)
        .fetch_one(&pool)
        .await
        .expect("load mixed-version target status");
    assert_eq!(status, "awaiting_user");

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
    let channel_id = "1479671301387059212";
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

/// One row per record kind, each on its own canonical channel unless the name says it
/// has no identity; `None` leaves the record NULL (legacy).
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
            // Passes the coarse SQL check; only the full decode sees the unknown field.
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

const KEPT: [&str; 7] = [
    "c-pending",
    "d-bound",
    "e-future",
    "f-json-null",
    "g-retired-extra",
    "h-retired-other-owner",
    "i-retired-no-identity",
];

#[tokio::test]
async fn hosted_execution_bulk_cleanup_keeps_live_and_unknown_rows_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_retention(&pool, "disc-", "2000", "disconnected", false).await;
    insert_session(&pool, "idle-legacy", "idle", None).await;

    assert_eq!(cleanup_disconnected_sessions_pg(&pool).await.unwrap(), 2);
    let mut expected: Vec<String> = KEPT.iter().map(|name| format!("disc-{name}")).collect();
    expected.push("idle-legacy".into());
    assert_eq!(remaining_keys(&pool).await, expected);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn hosted_execution_thread_gc_keeps_live_unknown_and_changed_rows_pg() {
    // Keys name tmux sessions, so markers are read from an isolated runtime root.
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let prefix = "test-host:AgentDesk-claude-gc-";
    seed_retention(&pool, prefix, "3000", "idle", true).await;
    // During the external probe one row gets a new incarnation, another a new channel.
    let (pending, rehomed) = (
        format!("{prefix}z-then-pending"),
        format!("{prefix}z-then-rehomed"),
    );
    for (index, key) in [&pending, &rehomed].into_iter().enumerate() {
        let channel = format!("30009{index}");
        insert_session(
            &pool,
            key,
            "idle",
            Some(&format!("150062837182942839{index}")),
        )
        .await;
        set_identity(&pool, key, &channel).await;
        set_raw(
            &pool,
            key,
            Some(wire(&record(&owner(&channel), "n1", HostedState::Retired))),
        )
        .await;
    }
    let pending_again = wire(&record(&owner("300090"), "n2", HostedState::Pending));
    let deleted = gc_stale_thread_sessions_with_probe_pg(&pool, |key| {
        let (pool, pending_again) = (pool.clone(), pending_again.clone());
        let (pending, rehomed) = (pending.clone(), rehomed.clone());
        async move {
            if key == pending {
                set_raw(&pool, &key, Some(pending_again)).await;
            } else if key == rehomed {
                set_identity(&pool, &key, "300092").await;
            }
            SessionPresence::Missing
        }
    })
    .await;
    let mut deleted = deleted;
    deleted.sort();
    assert_eq!(
        deleted,
        [format!("{prefix}a-legacy"), format!("{prefix}b-retired")]
    );
    let mut kept: Vec<String> = KEPT.iter().map(|name| format!("{prefix}{name}")).collect();
    kept.extend([pending, rehomed]);
    kept.sort();
    assert_eq!(remaining_keys(&pool).await, kept);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn hosted_execution_explicit_delete_refuses_live_and_unknown_rows_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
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
    for key in ["del-a-legacy", "del-b-retired"] {
        let result = delete_session_by_key_pg(&pool, key).await.unwrap();
        assert!(result.session_id.is_some(), "{key}");
        assert_eq!(result.deleted, 1, "{key}");
    }
    let kept: Vec<String> = KEPT.iter().map(|name| format!("del-{name}")).collect();
    assert_eq!(remaining_keys(&pool).await, kept);
    pool.close().await;
    db.drop().await;
}

fn owner_other() -> HostedOwner {
    owner("1479671301387059999")
}

#[tokio::test]
async fn canonical_identity_foreign_handoff_resolver_and_hook_converge_pg() {
    let Some(test_db) = CanonicalIdentityPgDatabase::create().await else {
        return;
    };
    let pool = test_db.migrate().await;
    let channel = "1490141485167808532";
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
        // Repeated tuple lookups must keep the new owner beside the released shell.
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
    let channel = "1480531508820185241";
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

        // The old-name tmux coming back must not reclaim the identity from the live row.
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
    // Hold only the identity fence so neither call can hide behind a shared locator.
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
    let channel = "1490141485167808532";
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
