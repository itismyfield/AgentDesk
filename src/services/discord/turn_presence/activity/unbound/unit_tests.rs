use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::test_support::{TOKEN, owner, record, wire};
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::discord::inflight;
use serde_json::json;

const CHANNEL: u64 = 69_180_001;

fn candidates(
    core: Option<&str>,
    fallback: &[RegisteredChannelBinding],
    events: Vec<BindingEvent>,
    row: Option<InflightTurnState>,
) -> Result<Candidates, String> {
    observe_candidates(
        CHANNEL,
        &ProviderKind::Claude,
        core,
        fallback,
        &events,
        &Ok(row),
    )
}
fn row(channel: u64, name: &str) -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        Some("s0u".into()),
        1,
        0,
        0,
        "fixture".into(),
        None,
        Some(name.into()),
        None,
        None,
        0,
    )
}
fn config(channel: u64, herdr: bool) -> Config {
    let extra = if herdr {
        format!(
            "session_hosts:\n  herdr:\n    endpoints:\n      fixture: {{execution_node: test-node, socket_path: /adk/herdr.sock, herdr_home: /adk/herdr, herdr_session: agentdesk}}\n    channels: {{'{channel}': fixture}}\n"
        )
    } else {
        String::new()
    };
    serde_yaml::from_str(&format!("server: {{}}\ncluster: {{instance_id: test-node}}\nagents:\n  - id: fixture\n    name: fixture\n    channels:\n      claude: {{id: '{channel}', runtime: tui}}\n{extra}")).unwrap()
}
fn evidence(lookup: &HostedLookup, key: &str, name: &str) -> SessionTargetEvidence {
    SessionTargetEvidence {
        session_key: Some(key.into()),
        session_name: Some(name.into()),
        session_record: session_record_witness(lookup),
        inflight_locator: HostWitness::Absent,
        host_marker: HostWitness::Absent,
        ..SessionTargetEvidence::unread()
    }
}
fn scope(
    config: &Config,
    owner: &HostedOwner,
    key: &str,
    (exact, canonical): (&HostedLookup, &HostedLookup),
    evidence: Result<SessionTargetEvidence, String>,
    marker: HostKindMarker,
    row: &Result<Option<InflightTurnState>, String>,
) -> Scope {
    // Hosting is read from the boot section, so boot with this config's.
    let _hosts = crate::config::session_hosts::force_config_for_test(config);
    host_scope(HostReads {
        channel: owner.channel_id.parse().unwrap(),
        registration: owner.channel_id.parse().unwrap(),
        provider: &ProviderKind::Claude,
        token_hash: TOKEN,
        name: &owner.logical_key,
        config,
        expected_owner: owner,
        exact_key: key,
        exact,
        canonical,
        legacy_absence: false,
        evidence,
        marker,
        inflight: row,
    })
    .result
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
    inflight::seed_session_row_keyed(&pool, &key, CHANNEL, None).await;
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
            &key,
            (&local, &canonical),
            Ok(evidence(&local, &key, &owner.logical_key)),
            HostKindMarker::Absent,
            &Ok(None)
        ),
        Scope::LocalInventory
    );
    assert_eq!(
        scope(
            &config,
            &owner,
            &key,
            (&HostedLookup::Missing, &canonical),
            Ok(evidence(&HostedLookup::Missing, &key, &owner.logical_key)),
            HostKindMarker::Absent,
            &Ok(None)
        ),
        Scope::Hold("exact_canonical_mismatch")
    );
    let other_key = format!("claude/{TOKEN}/foreign:other");
    inflight::seed_session_row_keyed(&pool, &other_key, CHANNEL + 1, None).await;
    let other = lookup(&pool, &other_key).await;
    assert_eq!(
        scope(
            &config,
            &owner,
            &key,
            (&local, &other),
            Ok(evidence(&local, &key, &owner.logical_key)),
            HostKindMarker::Absent,
            &Ok(None)
        ),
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
        scope(
            &config,
            &owner,
            &key,
            (&local, &changed),
            Ok(evidence(&local, &key, &owner.logical_key)),
            HostKindMarker::Absent,
            &Ok(None)
        ),
        Scope::Hold("exact_canonical_mismatch")
    );
    let missing = HostedLookup::Missing;
    let no_row = evidence(&missing, &key, &owner.logical_key);
    assert_eq!(
        scope(
            &config,
            &owner,
            &key,
            (&missing, &missing),
            Ok(no_row.clone()),
            HostKindMarker::Absent,
            &Ok(None)
        ),
        Scope::LocalInventory
    );
    assert!(matches!(
        resolve_session_target(
            SessionTargetInput::SessionKey(key.clone()),
            &Evidence(no_row.clone())
        )
        .host,
        TargetHost::Unknown(_)
    ));
    let mut traced = no_row;
    traced.process_registry_hit = true;
    assert!(matches!(
        scope(
            &config,
            &owner,
            &key,
            (&missing, &missing),
            Ok(traced),
            HostKindMarker::Absent,
            &Ok(None)
        ),
        Scope::Hold(_)
    ));
    let mut tmux_trace = evidence(&missing, &key, &owner.logical_key);
    tmux_trace.runtime_kind_marker =
        Some(crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper);
    assert!(matches!(
        scope(
            &config,
            &owner,
            &key,
            (&missing, &missing),
            Ok(tmux_trace),
            HostKindMarker::Absent,
            &Ok(None)
        ),
        Scope::Hold(_)
    ));
    assert!(matches!(
        scope(
            &config,
            &owner,
            &other_key,
            (&local, &local),
            Ok(evidence(&local, &key, &owner.logical_key)),
            HostKindMarker::Absent,
            &Ok(None)
        ),
        Scope::Hold(_)
    ));
}

// A disconnected pre-hosting row on a Herdr channel is no execution; a live status or a host
// marker keeps the same row held.
#[tokio::test]
async fn u_host_scope_herdr_legacy_disconnected_quiet_row_is_absent_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (owner, herdr) = (test_owner(CHANNEL), HostKindMarker::Known(HostKind::Herdr));
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    inflight::seed_session_row_keyed(&pool, &key, CHANNEL, None).await;
    let mut disconnected = None;
    for (status, marker) in [
        ("disconnected", HostKindMarker::Absent),
        ("disconnected", herdr),
        ("idle", HostKindMarker::Absent),
    ] {
        let set = sqlx::query("UPDATE sessions SET status = $1 WHERE session_key = $2");
        set.bind(status).bind(&key).execute(&pool).await.unwrap();
        let found = lookup(&pool, &key).await;
        // A status flip between the two snapshot reads must break their equality (rv P1).
        let first = disconnected.get_or_insert_with(|| found.clone());
        assert_eq!(*first == found, status == "disconnected", "{status}");
        let absent = status == "disconnected" && marker == HostKindMarker::Absent;
        let mut e = evidence(&found, &key, &owner.logical_key);
        e.host_marker = marker_witness(marker.clone());
        let got = scope(
            &config(CHANNEL, true),
            &owner,
            &key,
            (&found, &found),
            Ok(e),
            marker,
            &Ok(None),
        );
        assert_eq!(got == Scope::HerdrFirstCreate, absent, "{status} {got:?}");
        assert!(absent || got == Scope::Hold("hosted_active_or_unknown"));
    }
}

// A thread has no agent binding, so its scope ends before the boot entry read whatever its
// parent's policy or its own judged execution is; the absence read stays the configured channel's.
#[test]
fn u_thread_scope_ends_at_the_binding_gate() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host;
    let thread = CHANNEL + 7;
    let (config, owner) = (config(CHANNEL, true), test_owner(thread));
    let key =
        adk_session::build_namespaced_session_key(TOKEN, &ProviderKind::Claude, &owner.logical_key);
    let _child = force_relation_for_test(thread, Relation::Child { parent: CHANNEL });
    let missing = HostedLookup::Missing;
    let read = || {
        scope(
            &config,
            &owner,
            &key,
            (&missing, &missing),
            Ok(evidence(&missing, &key, &owner.logical_key)),
            HostKindMarker::Absent,
            &Ok(None),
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
    // The configured channel itself, with nothing judged in this process, still starts.
    let own = test_owner(CHANNEL);
    let first = scope(
        &config,
        &own,
        &key,
        (&missing, &missing),
        Ok(evidence(&missing, &key, &own.logical_key)),
        HostKindMarker::Absent,
        &Ok(None),
    );
    assert_eq!(first, Scope::HerdrFirstCreate);
}

#[path = "retired_unplaced_tests.rs"]
mod retired_unplaced;
