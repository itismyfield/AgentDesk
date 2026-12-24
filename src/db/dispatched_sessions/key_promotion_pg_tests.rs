use super::*;
use crate::db::test_postgres_db::TestPostgresDb;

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
    let (db, pool, old, new) = aliased_session().await;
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

fn params_without_nonce(key: &str) -> HookSessionUpsert<'_> {
    let mut value = params(key, "");
    value.turn_start_nonce = None;
    value
}
async fn aliased_session() -> (TestPostgresDb, PgPool, String, String) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (old, new) = (key("AgentDesk-claude-adk-cc"), key("adk-cc"));
    let mut fresh = params(&new, "new");
    fresh.status = "turn_active";
    upsert_hook_session_with_identity_pg(&pool, fresh, Some(identity()))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_key_aliases(session_key, session_id)
         SELECT $1, id FROM sessions WHERE session_key = $2",
    )
    .bind(&old)
    .bind(&new)
    .execute(&pool)
    .await
    .unwrap();
    (db, pool, old, new)
}

async fn state(pool: &PgPool) -> serde_json::Value {
    sqlx::query_scalar("SELECT jsonb_build_object('rows', (SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM sessions s), 'aliases', (SELECT jsonb_agg(to_jsonb(a) ORDER BY session_key) FROM session_key_aliases a))")
        .fetch_one(pool).await.unwrap()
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

    let (db, pool, old, new) = aliased_session().await;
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
        "SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key = $1",
    )
    .bind(&new)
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
