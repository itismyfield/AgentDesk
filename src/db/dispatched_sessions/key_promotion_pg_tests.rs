use super::key_promotion::*;
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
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
