use super::key_promotion::*;
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::platform::tmux::session_inventory::{self, Inventory};

const CHANNEL: &str = "81190201";
const TOKEN: &str = "discord_0123456789abcdef";

fn identity() -> CanonicalSessionIdentity<'static> {
    CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: TOKEN,
        channel_id: CHANNEL,
    }
}
fn params<'a>(key: &'a str, nonce: &'a str) -> HookSessionUpsert<'a> {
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
        channel_id: Some(CHANNEL),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: Some(nonce),
        dispatched_origin: false,
    }
}
fn key(name: &str) -> String {
    format!("claude/{TOKEN}/host:{name}")
}

#[tokio::test]
async fn session_webhook_keeps_newer_active_dispatch_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO kanban_cards (id, title) VALUES ('webhook-card', 'Webhook card')")
        .execute(&pool)
        .await
        .expect("create card");
    sqlx::query(
        "INSERT INTO task_dispatches (id, kanban_card_id, status, created_at) VALUES
         ('D1', 'webhook-card', 'completed', '2026-01-01T00:00:00Z'),
         ('D2', 'webhook-card', 'dispatched', '2026-01-01T00:00:01Z')",
    )
    .execute(&pool)
    .await
    .expect("create ordered dispatches for the card");

    let session_key = key("AgentDesk-claude-dispatch-webhook");
    let post = async |status: &str,
                      dispatch: Option<&str>,
                      start: Option<&str>,
                      nonce: Option<&str>,
                      legacy: bool| {
        let mut report = params_without_nonce(&session_key);
        report.status = status;
        report.active_dispatch_id = dispatch;
        report.turn_start_nonce = start;
        report.session_info = Some(dispatch.unwrap_or("no-dispatch"));
        if let Some(nonce) = nonce {
            upsert_hook_session_terminal_pg(&pool, report, Some(identity()), nonce).await
        } else if legacy {
            upsert_legacy_hook_session_pg(&pool, report).await
        } else {
            upsert_hook_session_with_identity_pg(&pool, report, Some(identity())).await
        }
    };
    let snapshot = || async {
        sqlx::query_as::<_, (Option<String>, String, String)>(
            "SELECT active_dispatch_id, status, session_info FROM sessions WHERE session_key = $1",
        )
        .bind(&session_key)
        .fetch_one(&pool)
        .await
        .expect("read webhook session state")
    };

    post("turn_active", Some("D1"), Some("n1"), None, false)
        .await
        .unwrap();
    assert_eq!(snapshot().await.0.as_deref(), Some("D1"));
    post("turn_active", Some("D2"), Some("n2"), None, false)
        .await
        .unwrap();
    let current = (Some("D2".into()), "turn_active".into(), "D2".into());
    assert_eq!(snapshot().await, current);

    for (status, nonce, legacy) in [
        ("turn_active", None, false),
        ("disconnected", None, true),
        ("idle", Some("n2"), false),
    ] {
        let replay = post(status, Some("D1"), None, nonce, legacy).await.unwrap();
        assert_eq!(snapshot().await, current, "late D1 {status} report");
        assert!(!replay.applied, "late D1 {status} report");
    }
    let wrong_nonce = post("idle", Some("D1"), None, Some("n1"), false)
        .await
        .unwrap_err();
    assert_eq!(
        wrong_nonce.conflict_kind(),
        Some(SessionIdentityConflictKind::OwnershipMismatch)
    );
    assert_eq!(snapshot().await, current);

    post("turn_active", None, None, None, false).await.unwrap();
    assert_eq!(
        snapshot().await,
        (
            Some("D2".into()),
            "turn_active".into(),
            "no-dispatch".into()
        )
    );
    post("idle", Some("D2"), None, Some("n2"), false)
        .await
        .unwrap();
    assert_eq!(
        snapshot().await,
        (Some("D2".into()), "idle".into(), "D2".into())
    );
    post("disconnected", Some("D2"), None, None, false)
        .await
        .unwrap();
    assert_eq!(snapshot().await, (None, "disconnected".into(), "D2".into()));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn session_webhook_alias_release_requires_the_slot_owner_pg() {
    let (db, pool, old, new, snapshot) = setup().await;
    promote(&pool, &snapshot, &new).await.unwrap();
    sqlx::query("INSERT INTO kanban_cards (id, title) VALUES ('webhook-card', 'Webhook card')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO task_dispatches (id, kanban_card_id, created_at) VALUES
         ('owner', 'webhook-card', '2026-01-01T00:00:00Z'),
         ('newer', 'webhook-card', '2026-01-01T00:00:01Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut owner = params(&new, "new");
    owner.status = "turn_active";
    owner.active_dispatch_id = Some("owner");
    let outcome = upsert_hook_session_with_identity_pg(&pool, owner, Some(identity()))
        .await
        .unwrap();
    assert!(outcome.applied);
    let before = state(&pool).await;

    let release = |nonce, active_dispatch_id| HookSessionUpsert {
        status: "disconnected",
        active_dispatch_id,
        ..params(&old, nonce)
    };
    let err = upsert_hook_session_with_identity_pg(
        &pool,
        release("old", Some("newer")),
        Some(identity()),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.conflict_kind(),
        Some(SessionIdentityConflictKind::OwnershipMismatch)
    );
    assert_eq!(state(&pool).await, before);

    let outcome = upsert_hook_session_with_identity_pg(
        &pool,
        release("new", Some("newer")),
        Some(identity()),
    )
    .await
    .unwrap();
    assert!(!outcome.applied);
    assert_eq!(state(&pool).await, before);

    let outcome =
        upsert_hook_session_with_identity_pg(&pool, release("new", None), Some(identity()))
            .await
            .unwrap();
    assert!(outcome.applied);
    let owner: Option<String> =
        sqlx::query_scalar("SELECT active_dispatch_id FROM sessions WHERE session_key = $1")
            .bind(&new)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(owner, None);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn key_promotion_recreation_commits_primary_alias_and_outcome_pg() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let dir = tempfile::tempdir().unwrap();
    let _namespace = session_inventory::test_support::ChannelNamespace::new(
        CHANNEL.parse().unwrap(),
        dir.path().join("isolated.sock"),
    );
    let observation = session_inventory::observe_inventory(CHANNEL.parse().unwrap());
    assert!(matches!(observation.inventory, Inventory::Empty(_)));
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (old, new) = (key("AgentDesk-claude-adk-cc"), key("adk-cc"));
    upsert_hook_session_with_identity_pg(&pool, params(&old, "old"), Some(identity()))
        .await
        .unwrap();
    let snapshot = discover_registration_pg(&pool, "claude", identity())
        .await
        .unwrap()
        .unwrap();
    let absent = || observation.current() && matches!(observation.inventory, Inventory::Empty(_));
    let witness = RegistrationWitness {
        snapshot: &snapshot,
        new_key: &new,
        new_nonce: "new",
        old_host_absent: &absent,
    };
    let outcome = register_hook_session_pg(&pool, params(&new, "new"), identity(), &witness)
        .await
        .unwrap();
    let primary: (i64, String, Option<String>) =
        sqlx::query_as("SELECT id, session_key, active_turn_nonce FROM sessions WHERE id = $1")
            .bind(snapshot.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let alias: Option<i64> =
        sqlx::query_scalar("SELECT session_id FROM session_key_aliases WHERE session_key = $1")
            .bind(&old)
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert_eq!(
        (primary, alias, outcome.session_key),
        (
            (snapshot.id, new.clone(), Some("new".into())),
            Some(snapshot.id),
            new
        )
    );
    pool.close().await;
    db.drop().await;
}

async fn setup() -> (TestPostgresDb, PgPool, String, String, RegistrationSnapshot) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (old, new) = (key("AgentDesk-claude-adk-cc"), key("adk-cc"));
    upsert_hook_session_with_identity_pg(&pool, params(&old, "old"), Some(identity()))
        .await
        .unwrap();
    let snapshot = discover_registration_pg(&pool, "claude", identity())
        .await
        .unwrap()
        .unwrap();
    (db, pool, old, new, snapshot)
}
async fn promote(
    pool: &PgPool,
    snapshot: &RegistrationSnapshot,
    new: &str,
) -> Result<HookSessionUpsertOutcome, HookSessionUpsertError> {
    let witness = RegistrationWitness {
        snapshot,
        new_key: new,
        new_nonce: "new",
        old_host_absent: &|| true,
    };
    let mut fresh = params(new, "new");
    fresh.status = "turn_active";
    register_hook_session_pg(pool, fresh, identity(), &witness).await
}
async fn state(pool: &PgPool) -> serde_json::Value {
    sqlx::query_scalar("SELECT jsonb_build_object('rows', (SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM sessions s), 'aliases', (SELECT jsonb_agg(to_jsonb(a) ORDER BY session_key) FROM session_key_aliases a))")
        .fetch_one(pool).await.unwrap()
}
fn params_without_nonce(key: &str) -> HookSessionUpsert<'_> {
    let mut value = params(key, "");
    value.turn_start_nonce = None;
    value
}

async fn seed_conflicting_alias(pool: &PgPool, primary: &str) {
    let foreign: i64 = sqlx::query_scalar("INSERT INTO sessions(session_key, provider, status) VALUES ('other:foreign', 'claude', 'idle') RETURNING id")
        .fetch_one(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "ALTER TABLE session_key_aliases DISABLE TRIGGER trg_session_key_aliases_locator_namespace",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO session_key_aliases(session_key, session_id) VALUES ($1, $2)")
        .bind(primary)
        .bind(foreign)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "ALTER TABLE session_key_aliases ENABLE TRIGGER trg_session_key_aliases_locator_namespace",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn native_completion_selector_borrows_one_connection_pg() {
    use crate::db::dispatched_sessions::rotation_selector::store_provider_selector_pg;
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    use crate::logging::pg_census::test_access::{acquire_census, census_pool};
    use tracing::instrument::WithSubscriber as _;

    let (db, pool, old, new, snapshot) = setup().await;
    promote(&pool, &snapshot, &new).await.unwrap();
    let measured = census_pool(&db.database_url, 1).await;
    let started = sqlx::query_scalar("SELECT NOW()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let (dispatch, acquires) = acquire_census();
    let store = async |locator: &str, session: &str| {
        store_provider_selector_pg(&measured, locator, session, CHANNEL, started)
            .with_subscriber(dispatch.clone())
            .await
    };
    assert!(store(&old, "completed-run").await.unwrap());
    let successful_acquires = acquires("unscoped");
    let stored: (String, String) = sqlx::query_as(
        "SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE id = $1",
    )
    .bind(snapshot.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, ("completed-run".into(), "completed-run".into()));

    record_recent_context_boundary(Some(&pool), CHANNEL, &CLEARED)
        .await
        .unwrap();
    let before_clear_retry = state(&pool).await;
    assert!(!store(&old, "stale-run").await.unwrap());
    assert_eq!(state(&pool).await, before_clear_retry);

    seed_conflicting_alias(&pool, &new).await;
    let before_conflict = state(&pool).await;
    let error = store(&new, "conflicting-run").await.unwrap_err();
    assert!(error.contains("EvidenceDivergence"), "{error}");
    assert_eq!(state(&pool).await, before_conflict);

    measured.close().await;
    pool.close().await;
    db.drop().await;
    assert_eq!(successful_acquires, 1, "selector store pool acquisitions");
}

#[tokio::test]
async fn key_promotion_conflicts_roll_back_every_column_and_alias_pg() {
    let (db, pool, old, new, snapshot) = setup().await;
    // A primary owned by another canonical row cannot be merged into this registration.
    sqlx::query("INSERT INTO sessions(session_key, provider, status, channel_id) VALUES ($1, 'claude', 'idle', '811999')")
        .bind(&new).execute(&pool).await.unwrap();
    let before = state(&pool).await;
    assert!(promote(&pool, &snapshot, &new).await.is_err());
    assert_eq!(state(&pool).await, before);
    sqlx::query("DELETE FROM sessions WHERE session_key = $1")
        .bind(&new)
        .execute(&pool)
        .await
        .unwrap();
    // A stale source snapshot and an incorrect requested nonce both preserve all columns.
    sqlx::query("UPDATE sessions SET active_turn_nonce = 'raced' WHERE session_key = $1")
        .bind(&old)
        .execute(&pool)
        .await
        .unwrap();
    let before = state(&pool).await;
    assert!(promote(&pool, &snapshot, &new).await.is_err());
    assert_eq!(state(&pool).await, before);
    let snapshot = discover_registration_pg(&pool, "claude", identity())
        .await
        .unwrap()
        .unwrap();
    let witness = RegistrationWitness {
        snapshot: &snapshot,
        new_key: &new,
        new_nonce: "different",
        old_host_absent: &|| true,
    };
    assert!(
        register_hook_session_pg(&pool, params(&new, "new"), identity(), &witness)
            .await
            .is_err()
    );
    assert_eq!(state(&pool).await, before);
    // Corrupt legacy alias evidence is refused too, without repairing or deleting it.
    seed_conflicting_alias(&pool, &old).await;
    let before = state(&pool).await;
    assert!(promote(&pool, &snapshot, &new).await.is_err());
    assert_eq!(state(&pool).await, before);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn key_promotion_live_failed_unknown_foreign_server_and_pending_hold_pg() {
    let (db, pool, _old, new, snapshot) = setup().await;
    for label in ["live", "probe_failed", "unknown", "different_server"] {
        let before = state(&pool).await;
        let absent = || false;
        let witness = RegistrationWitness {
            snapshot: &snapshot,
            new_key: &new,
            new_nonce: "new",
            old_host_absent: &absent,
        };
        assert!(
            register_hook_session_pg(&pool, params(&new, "new"), identity(), &witness)
                .await
                .is_err(),
            "{label}"
        );
        assert_eq!(state(&pool).await, before, "{label}");
    }
    let before = state(&pool).await;
    let host_absent = std::sync::atomic::AtomicBool::new(true);
    let reappeared = std::sync::atomic::AtomicBool::new(false);
    let absence_changed = || {
        let absent = host_absent.swap(false, std::sync::atomic::Ordering::SeqCst);
        if !absent {
            reappeared.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        absent
    };
    let witness = RegistrationWitness {
        snapshot: &snapshot,
        new_key: &new,
        new_nonce: "new",
        old_host_absent: &absence_changed,
    };
    let conflict = register_hook_session_pg(&pool, params(&new, "new"), identity(), &witness)
        .await
        .unwrap_err();
    assert!(reappeared.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        conflict.conflict_kind(),
        Some(SessionIdentityConflictKind::OwnershipMismatch)
    );
    assert_eq!(
        state(&pool).await,
        before,
        "host change after actor UPDATE must roll back"
    );
    let pending = crate::db::dispatched_sessions::hosted_execution::test_support::pending(
        &crate::db::dispatched_sessions::hosted_execution::test_support::owner(CHANNEL),
        "pending",
    );
    sqlx::query("UPDATE sessions SET hosted_execution = $1 WHERE id = $2")
        .bind(serde_json::to_value(pending).unwrap())
        .bind(snapshot.id)
        .execute(&pool)
        .await
        .unwrap();
    let snapshot = discover_registration_pg(&pool, "claude", identity())
        .await
        .unwrap()
        .unwrap();
    let before = state(&pool).await;
    assert!(promote(&pool, &snapshot, &new).await.is_err());
    assert_eq!(state(&pool).await, before);
    pool.close().await;
    db.drop().await;
}

async fn wait_for_locator_wait(pool: &PgPool, key: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND classid = 4913 AND objid = (hashtext('locator:' || $1)::bigint & 4294967295))")
                .bind(key).fetch_one(pool).await.unwrap();
            if waiting { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("registration must reach the held locator");
}

#[tokio::test]
async fn key_promotion_locator_locks_precede_identity_and_do_not_deadlock_pg() {
    let (db, pool, old, new, snapshot) = setup().await;
    let mut held = pool.begin().await.unwrap();
    acquire_locator_lock(&mut held, &old).await.unwrap();
    let task_pool = pool.clone();
    let task_new = new.clone();
    let task = tokio::spawn(async move { promote(&task_pool, &snapshot, &task_new).await });
    wait_for_locator_wait(&pool, &old).await;
    let can_lock: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(4913, hashtext($1))")
        .bind(format!("identity:discord_channel:claude:{TOKEN}:{CHANNEL}"))
        .fetch_one(&mut *held)
        .await
        .unwrap();
    held.commit().await.unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        can_lock,
        "registration must not hold identity while waiting for old locator"
    );
    assert_eq!(result.unwrap().session_key, new);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn key_promotion_overlapping_old_hook_is_fenced_after_commit_pg() {
    let (db, pool, old, new, snapshot) = setup().await;
    let mut held = pool.begin().await.unwrap();
    acquire_locator_lock(&mut held, &new).await.unwrap();
    let task_pool = pool.clone();
    let task_new = new.clone();
    let registration = tokio::spawn(async move { promote(&task_pool, &snapshot, &task_new).await });
    wait_for_locator_wait(&pool, &new).await;
    let hook_pool = pool.clone();
    let hook_old = old.clone();
    let hook = tokio::spawn(async move {
        upsert_hook_session_terminal_pg(
            &hook_pool,
            params_without_nonce(&hook_old),
            Some(identity()),
            "old",
        )
        .await
    });
    wait_for_locator_wait(&pool, &old).await;
    held.commit().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        assert_eq!(registration.await.unwrap().unwrap().session_key, new);
        assert!(hook.await.unwrap().is_err());
    })
    .await
    .unwrap();
    let current: (String, Option<String>, Option<String>) = sqlx::query_as("SELECT session_key, active_turn_nonce, status FROM sessions WHERE identity_kind = 'discord_channel'").fetch_one(&pool).await.unwrap();
    assert_eq!(
        current,
        (new, Some("new".into()), Some("turn_active".into()))
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn key_promotion_consumes_only_its_new_key_alias_pg() {
    for foreign in [false, true] {
        let (db, pool, old, new, snapshot) = setup().await;
        let owner = if foreign {
            sqlx::query_scalar("INSERT INTO sessions(session_key, provider, status) VALUES ('other:alias-owner', 'claude', 'idle') RETURNING id")
                .fetch_one(&pool).await.unwrap()
        } else {
            snapshot.id
        };
        sqlx::query("INSERT INTO session_key_aliases(session_key, session_id) VALUES ($1, $2)")
            .bind(&new)
            .bind(owner)
            .execute(&pool)
            .await
            .unwrap();
        let before = state(&pool).await;
        let outcome = promote(&pool, &snapshot, &new).await;
        if foreign {
            assert!(outcome.is_err());
            assert_eq!(state(&pool).await, before);
        } else {
            let outcome = outcome.unwrap();
            let primary: (String, Option<String>) =
                sqlx::query_as("SELECT session_key, active_turn_nonce FROM sessions WHERE id=$1")
                    .bind(snapshot.id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let old_alias: i64 = sqlx::query_scalar(
                "SELECT session_id FROM session_key_aliases WHERE session_key=$1",
            )
            .bind(&old)
            .fetch_one(&pool)
            .await
            .unwrap();
            let new_alias: Option<i64> = sqlx::query_scalar(
                "SELECT session_id FROM session_key_aliases WHERE session_key=$1",
            )
            .bind(&new)
            .fetch_optional(&pool)
            .await
            .unwrap();
            assert_eq!(
                (primary, old_alias, new_alias, outcome.session_key),
                ((new.clone(), Some("new".into())), snapshot.id, None, new)
            );
        }
        pool.close().await;
        db.drop().await;
    }
}
