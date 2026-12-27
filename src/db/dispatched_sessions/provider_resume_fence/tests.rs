use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedObservation};

fn observation(id: i64, record: &HostedExecution) -> HostedObservation {
    HostedObservation::for_test(id, Some(wire(record)))
}
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record, wire};
use crate::db::dispatched_sessions::hosted_execution::{HostedState, http_force};
use crate::db::test_postgres_db::TestPostgresDb;

fn fixture(channel: &str) -> HostedOwner {
    let mut owner = owner(channel);
    owner.logical_key = format!("AgentDesk-claude-{channel}");
    owner
}

async fn seed(pool: &PgPool, owner: &HostedOwner, raw: Option<Value>) -> (i64, String) {
    let key = format!(
        "{}/{}/fixture:{}",
        owner.provider, owner.discord_token_hash, owner.logical_key
    );
    let id = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
             channel_id, claude_session_id, raw_provider_session_id, hosted_execution)
         VALUES ($1, $2, 'discord_channel', $3, $4, 'old-selector', 'old-selector', $5)
         RETURNING id",
    )
    .bind(&key)
    .bind(&owner.provider)
    .bind(&owner.discord_token_hash)
    .bind(&owner.channel_id)
    .bind(raw)
    .fetch_one(pool)
    .await
    .unwrap();
    (id, key)
}

async fn selectors(pool: &PgPool, id: i64) -> (Option<String>, Option<String>) {
    sqlx::query_as("SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn legacy_locator_clear_rejects_other_channel_and_namespace_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = fixture("resume-fence-legacy-owner");
    for (suffix, token, channel) in [
        (
            "channel",
            owner.discord_token_hash.as_str(),
            Some("another-channel"),
        ),
        ("namespace", "another-token", None),
    ] {
        let key = format!("claude/{token}/fixture:{suffix}");
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, channel_id, claude_session_id)
             VALUES ($1, 'claude', $2, 'old-selector')",
        )
        .bind(&key)
        .bind(channel)
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            set_for_channel_pg(&pool, &owner.provider, identity(&owner), &key)
                .await
                .is_err()
        );
        assert_eq!(load_by_resolved_key_pg(&pool, &key).await.unwrap(), None);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn held_clear_requires_exact_execution_and_preserves_successor_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = fixture("resume-fence-held");
    let old = record(&owner, "old-execution", HostedState::Bound);
    let (id, key) = seed(&pool, &owner, Some(wire(&old))).await;
    let mut wrong = old.clone();
    wrong.owner.owner_node = "other-owner".into();
    assert!(
        !observation(id, &wrong)
            .set_resume_fence_pg(&pool, None)
            .await
            .unwrap()
    );
    let successor = record(&owner, "new-execution", HostedState::Bound);
    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
        .bind(id)
        .bind(wire(&successor))
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        !observation(id, &old)
            .set_resume_fence_pg(&pool, None)
            .await
            .unwrap()
    );
    assert_eq!(
        selectors(&pool, id).await,
        (Some("old-selector".into()), Some("old-selector".into()))
    );
    assert_eq!(load_by_resolved_key_pg(&pool, &key).await.unwrap(), None);
    assert!(
        observation(id, &successor)
            .set_resume_fence_pg(&pool, None)
            .await
            .unwrap()
    );
    assert_eq!(selectors(&pool, id).await, (None, None));
    assert!(
        load_by_resolved_key_pg(&pool, &key)
            .await
            .unwrap()
            .is_some()
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn only_the_captured_token_releases_the_current_clear_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = fixture("resume-fence-rollover");
    let (id, key) = seed(&pool, &owner, None).await;
    let first = set_for_channel_pg(&pool, &owner.provider, identity(&owner), &key)
        .await
        .unwrap();
    let second = set_for_channel_pg(&pool, &owner.provider, identity(&owner), &key)
        .await
        .unwrap();
    assert_ne!(first.token, second.token);
    let (stale, fresh) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    assert!(!release_pg(&pool, &first, &stale).await.unwrap());
    assert_eq!(
        load_for_owner_pg(&pool, &owner).await.unwrap(),
        Some(second.clone())
    );
    assert_eq!(
        selectors(&pool, id).await,
        (Some("old-selector".into()), Some("old-selector".into()))
    );
    assert!(release_pg(&pool, &second, &fresh).await.unwrap());
    assert_eq!(load_for_owner_pg(&pool, &owner).await.unwrap(), None);
    assert_eq!(
        selectors(&pool, id).await,
        (Some(fresh.clone()), Some(fresh.clone()))
    );
    assert!(!release_pg(&pool, &second, &stale).await.unwrap());
    assert_eq!(
        selectors(&pool, id).await,
        (Some(fresh.clone()), Some(fresh))
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn codex_selector_clear_does_not_install_an_unreleasable_claude_fence_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut owner = fixture("resume-fence-codex");
    owner.provider = "codex".into();
    let mut bound = record(&owner, "codex-execution", HostedState::Bound);
    bound.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
    let (id, key) = seed(&pool, &owner, Some(wire(&bound))).await;
    assert!(
        observation(id, &bound)
            .set_resume_fence_pg(&pool, None)
            .await
            .unwrap()
    );
    assert_eq!(selectors(&pool, id).await, (None, None));
    assert_eq!(load_by_resolved_key_pg(&pool, &key).await.unwrap(), None);
    let mut retired = bound.clone();
    retired.state = HostedState::Retired;
    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
        .bind(id)
        .bind(wire(&retired))
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        http_force::clear_after_retirement_pg(&pool, id, &bound)
            .await
            .unwrap()
    );
    assert_eq!(load_by_resolved_key_pg(&pool, &key).await.unwrap(), None);
    assert!(
        set_for_channel_pg(&pool, &owner.provider, identity(&owner), &key)
            .await
            .is_err()
    );
    pool.close().await;
    db.drop().await;
}
