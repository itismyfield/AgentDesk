use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::test_support::{TOKEN, owner, record, wire};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::session_host::HostKind;
use serde_json::json;

const CHANNEL: u64 = 69_180_001;

fn candidates(
    core: Option<&str>,
    fallback: &[RegisteredChannelBinding],
    events: Vec<BindingEvent>,
) -> Result<Candidates, String> {
    observe_candidates(CHANNEL, &ProviderKind::Claude, core, fallback, &events)
}
fn config(channel: u64, hosted: bool) -> Config {
    let extra = if hosted {
        format!(
            "session_hosts:\n  herdr_core:\n    endpoints:\n      fixture: {{execution_node: test-node, socket_path: /adk/hosted.sock}}\n    channels: {{'{channel}': fixture}}\n"
        )
    } else {
        String::new()
    };
    serde_yaml::from_str(&format!("server: {{}}\ncluster: {{enabled: true, instance_id: test-node, gateway_preferred_instance_id: test-node}}\nagents:\n  - id: fixture\n    name: fixture\n    channels:\n      claude: {{id: '{channel}', runtime: tui}}\n{extra}")).unwrap()
}
fn scope(
    config: &Config,
    owner: &HostedOwner,
    (exact, canonical): (&HostedLookup, &HostedLookup),
    marker: HostKindMarker,
) -> Scope {
    let _hosts = crate::config::session_hosts::force_config_for_test(config);
    host_scope_result(HostReads {
        channel: owner.channel_id.parse().unwrap(),
        registration: owner.channel_id.parse().unwrap(),
        policy_host: &thread_host::parent_policy(owner.channel_id.parse().unwrap()),
        ended_at: None,
        provider: &ProviderKind::Claude,
        token_hash: TOKEN,
        name: &owner.logical_key,
        config,
        expected_owner: owner,
        exact,
        canonical,
        ended_legacy: false,
        runtime: None,
        marker: &marker,
    })
}
fn test_owner(channel: u64) -> HostedOwner {
    let mut owner = owner(&channel.to_string());
    owner.logical_key = ProviderKind::Claude.build_tmux_session_name("s0u-host");
    owner
}
async fn lookup(pool: &sqlx::PgPool, key: &str) -> HostedLookup {
    load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await
}

#[tokio::test]
async fn u_local_row_identity_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = test_owner(CHANNEL);
    let config = config(CHANNEL, false);
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(
        &pool, &key, CHANNEL, None,
    )
    .await;
    let local = lookup(&pool, &key).await;
    let canonical = load_hosted_execution_pg(
        &pool,
        HostedLookupKey::Canonical {
            provider: "claude",
            identity: CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: TOKEN,
                channel_id: &CHANNEL.to_string(),
            },
        },
    )
    .await;
    assert_eq!(
        scope(
            &config,
            &owner,
            (&local, &canonical),
            HostKindMarker::Absent,
        ),
        Scope::Hold("host_unconfigured")
    );
    assert_eq!(
        scope(
            &config,
            &owner,
            (&HostedLookup::Missing, &canonical),
            HostKindMarker::Absent,
        ),
        Scope::Hold("exact_canonical_mismatch")
    );
    let other_key = format!("claude/{TOKEN}/foreign:other");
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(
        &pool,
        &other_key,
        CHANNEL + 1,
        None,
    )
    .await;
    let other = lookup(&pool, &other_key).await;
    assert_eq!(
        scope(&config, &owner, (&local, &other), HostKindMarker::Absent),
        Scope::Hold("exact_canonical_mismatch")
    );
    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
        .bind(&key)
        .bind(json!({"schema": 99}))
        .execute(&pool)
        .await
        .unwrap();
    let changed = lookup(&pool, &key).await;
    let (HostedLookup::Found(a), HostedLookup::Found(b)) = (&local, &changed) else {
        panic!("lookups failed");
    };
    assert_eq!(a.session_id(), b.session_id());
    assert_ne!(a, b);
    assert_eq!(
        scope(&config, &owner, (&local, &changed), HostKindMarker::Absent),
        Scope::Hold("exact_canonical_mismatch")
    );
    let missing = HostedLookup::Missing;
    assert_eq!(
        scope(
            &config,
            &owner,
            (&missing, &missing),
            HostKindMarker::Absent,
        ),
        Scope::Hold("host_unconfigured")
    );
    for (marker, reason) in [
        (
            HostKindMarker::Unrecognized("process".into()),
            "witness_unrecognized",
        ),
        (
            HostKindMarker::ReadFailed("permission denied".into()),
            "probe_failed",
        ),
    ] {
        assert_eq!(
            scope(&config, &owner, (&missing, &missing), marker),
            Scope::Hold(reason)
        );
    }
}

#[tokio::test]
async fn u_host_scope_hosted_legacy_disconnected_quiet_row_is_absent_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (owner, hosted) = (
        test_owner(CHANNEL),
        HostKindMarker::Known(HostKind::HerdrCore),
    );
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(
        &pool, &key, CHANNEL, None,
    )
    .await;
    let mut disconnected = None;
    for (status, marker) in [
        ("disconnected", HostKindMarker::Absent),
        ("disconnected", hosted),
        ("idle", HostKindMarker::Absent),
    ] {
        let set = sqlx::query("UPDATE sessions SET status = $1 WHERE session_key = $2");
        set.bind(status).bind(&key).execute(&pool).await.unwrap();
        let found = lookup(&pool, &key).await;
        let first = disconnected.get_or_insert_with(|| found.clone());
        assert_eq!(*first == found, status == "disconnected", "{status}");
        let absent = status == "disconnected" && marker == HostKindMarker::Absent;
        let got = scope(&config(CHANNEL, true), &owner, (&found, &found), marker);
        assert_eq!(got == Scope::HostedFirstCreate, absent, "{status} {got:?}");
        assert!(absent || got == Scope::Hold("hosted_active_or_unknown"));
    }
}

#[test]
fn u_thread_scope_ends_at_the_binding_gate() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host;
    let thread = CHANNEL + 7;
    let (config, owner) = (config(CHANNEL, true), test_owner(thread));
    let _child = force_relation_for_test(thread, Relation::Child { parent: CHANNEL });
    let missing = HostedLookup::Missing;
    let read = || {
        scope(
            &config,
            &owner,
            (&missing, &missing),
            HostKindMarker::Absent,
        )
    };
    assert_eq!(read(), Scope::Hold("host_unsupported"));
    thread_host::record_judged(
        thread,
        &crate::services::provider::ProviderKind::Claude,
        Some(true),
    );
    assert_eq!(read(), Scope::Hold("host_unsupported"));
    thread_host::record_judged(
        thread,
        &crate::services::provider::ProviderKind::Claude,
        None,
    );
    let own = test_owner(CHANNEL);
    let first = scope(&config, &own, (&missing, &missing), HostKindMarker::Absent);
    assert_eq!(first, Scope::HostedFirstCreate);
}

#[path = "retired_unplaced_tests.rs"]
mod retired_unplaced;
