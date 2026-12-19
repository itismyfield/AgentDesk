use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;
use crate::services::discord::inflight::seed_session_row_keyed;

const CHANNEL: u64 = 1_479_671_301_387_059_700;

fn key(name: &str) -> String {
    format!("claude/{TOKEN}/mac-mini:{name}")
}

async fn verdict(pool: Option<&PgPool>, key: Option<&str>, tmux: Option<&str>) -> String {
    match for_turn(pool, &ProviderKind::Claude, CHANNEL, key, tmux).await {
        None => "no tmux".to_string(),
        Some(TeardownClearance::Cleared(session, _)) => format!("cleared {}", session.name()),
        Some(TeardownClearance::Refused(..)) => "refused".to_string(),
        Some(TeardownClearance::Unkeyed(_)) => "unkeyed".to_string(),
        Some(TeardownClearance::Returned(_)) => "returned".to_string(),
    }
}

// A channel's first turn has no sessions row until its writer posts one, so the verdict
// must follow that post: before it the turn is refused, after it the row admits it.
#[tokio::test]
async fn a_turn_is_cleared_only_by_the_row_its_writer_posted_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (name, first) = ("w2a-first-turn", key("w2a-first-turn"));
    let judged = |key| verdict(Some(&pool), key, Some(name));
    assert_eq!(
        judged(Some(&first)).await,
        "refused",
        "Missing is no legacy answer"
    );
    seed_session_row_keyed(&pool, &first, CHANNEL, None).await;
    assert_eq!(judged(Some(&first)).await, format!("cleared {name}"));
    assert_eq!(
        judged(None).await,
        "unkeyed",
        "only a turn with no key stays name-only"
    );
    let no_tmux = verdict(Some(&pool), Some(&first), None).await;
    assert_eq!(no_tmux, "no tmux");
    let no_pool = verdict(None, Some(&first), Some(name)).await;
    assert_eq!(
        no_pool, "refused",
        "a keyed turn without a pool is not unkeyed"
    );
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let parent = CHANNEL + 1;
    let hosts =
        crate::config::session_hosts::force_for_test(Some("mac-mini"), &[(parent, "mac-mini")]);
    let direct = for_turn(Some(&pool), &ProviderKind::Claude, parent, None, Some(name))
        .await
        .unwrap();
    assert!(direct.create_permit().is_none());
    use crate::services::session_host::{SessionPresence, host_decision::force_presence_for_test};
    force_presence_for_test(name, SessionPresence::Present);
    for parent in [parent, CHANNEL + 2] {
        let relation = force_relation_for_test(CHANNEL, Relation::Child { parent });
        let turn = for_turn(
            Some(&pool),
            &ProviderKind::Claude,
            CHANNEL,
            Some(&first),
            Some(name),
        )
        .await
        .unwrap();
        let permit = turn
            .create_permit()
            .expect("a live tmux child keeps its execution");
        assert_eq!(permit.verify(Some(CHANNEL), ProviderKind::Claude), Ok(()));
        assert!(permit.verify(Some(parent), ProviderKind::Claude).is_err());
        assert!(permit.verify(Some(CHANNEL), ProviderKind::Codex).is_err());
        if parent == CHANNEL + 1 {
            let held = for_turn(
                None,
                &ProviderKind::Claude,
                CHANNEL,
                Some(&first),
                Some(name),
            )
            .await
            .unwrap();
            assert!(held.create_permit().is_none());
        }
        drop(relation);
    }
    drop(hosts);
    pool.close().await;
    db.drop().await;
}

// A scheduled-snapshot turn owns a separate row on the channel; its own exact key admits
// it, where also reading the channel's canonical row would make two rows disagree.
#[tokio::test]
async fn a_snapshot_turn_is_judged_by_its_own_row_only_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (channel_name, snapshot_name) = ("w2a-channel", "w2a-snapshot");
    seed_session_row_keyed(&pool, &key(channel_name), CHANNEL, None).await;
    let (snapshot, channel) = (key(snapshot_name), CHANNEL.to_string());
    let params = HookSessionUpsert {
        session_key: &snapshot,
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
        channel_id: Some(&channel),
        claude_session_id: None,
        raw_provider_session_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    };
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::ScheduledSnapshot,
        discord_token_hash: TOKEN,
        channel_id: &channel,
    };
    let upsert = upsert_hook_session_with_identity_pg(&pool, params, Some(identity));
    upsert.await.unwrap();
    for name in [snapshot_name, channel_name] {
        let judged = verdict(Some(&pool), Some(&key(name)), Some(name)).await;
        assert_eq!(judged, format!("cleared {name}"));
    }
    pool.close().await;
    db.drop().await;
}
