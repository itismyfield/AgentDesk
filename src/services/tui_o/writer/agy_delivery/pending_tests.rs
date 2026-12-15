use super::*;
use crate::db::dispatched_sessions::hosted_execution::{ExpectedExecution, test_support};
use crate::services::herdr_launch::{EvidenceProbe, HerdrCreateOutcome, HerdrCreateRequest};
use crate::services::session_host::{EvidenceGap, RestoreResume, ServerWitness};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Host(AtomicUsize);

impl HerdrLaunchHost for Host {
    fn mode(&self, _: &HerdrLaunchEndpoint) -> crate::config::session_hosts::EndpointMode {
        crate::config::session_hosts::EndpointMode::LegacyDedicated
    }

    fn restore_resume(&self, _: &HerdrLaunchEndpoint) -> RestoreResume {
        RestoreResume::Off {
            witness: ServerWitness::for_test(1),
        }
    }

    fn create(&self, _: &HerdrCreateRequest) -> HerdrCreateOutcome {
        self.0.fetch_add(1, Ordering::SeqCst);
        HerdrCreateOutcome::Created {
            pane_id: "w1:p1".into(),
        }
    }

    fn launch_evidence(&self, probe: &EvidenceProbe) -> Result<ExpectedExecution, EvidenceGap> {
        if self.0.load(Ordering::SeqCst) == 1 {
            return Err(EvidenceGap::NoneYet);
        }
        let mut evidence = test_support::expected(&probe.execution_nonce, 100);
        evidence.binding_provider = probe.provider.clone();
        Ok(evidence)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn recorded_failed_bind_holds_until_absence_then_allows_one_successor_pg() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut owner = test_support::owner("1479671301387059300");
    owner.provider = "antigravity".into();
    owner.logical_key = "AgentDesk-antigravity-hosted".into();
    owner.runtime_root = root.display().to_string();
    let channel = owner.channel_id.parse().unwrap();
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, instance_id) VALUES ($1, 'antigravity', 'idle', 'discord_channel', $2, $3, $4)")
        .bind(format!("antigravity/{}/{}:{}",owner.discord_token_hash,owner.owner_node,owner.logical_key))
        .bind(&owner.discord_token_hash).bind(&owner.channel_id).bind(&owner.owner_node)
        .execute(&pool).await.unwrap();
    let endpoint = HerdrLaunchEndpoint {
        execution_node: owner.owner_node.clone(),
        config_key: "herdr.default".into(),
        socket_addr: "/adk/herdr.sock".into(),
        herdr_session: "agentdesk".into(),
    };
    let host = Arc::new(Host(AtomicUsize::new(0)));
    let identity = SessionIdentityKind::DiscordChannel;
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let launch = async |execution_nonce| {
        let plan = RecordedStdio {
            logical_channel: channel,
            endpoint: endpoint.clone(),
            owner: owner.clone(),
            identity,
            execution_nonce,
            witness: ServerWitness::for_test(1),
        };
        let provider = agy_acp::lifecycle_tests::fake_launch(&root, "pending");
        let relay = Arc::new(
            RelayLaunch::prepare(
                &root.join("ar"),
                plan,
                &provider,
                "cfg".into(),
                Path::new("/bin/false"),
            )
            .unwrap(),
        );
        launch_bound(&pool, channel, &relay, host.clone(), &gate, epoch).await
    };
    let first = Uuid::new_v4();
    assert_eq!(
        launch(first).await.unwrap_err(),
        "agy launch is not bound to its approved execution"
    );
    let live = |record: &HostedExecution, _: &HerdrLaunchEndpoint| {
        let seen = test_support::expected(&record.execution_nonce, 100);
        Some(PaneReading::Present {
            root: seen.root,
            provider: PaneProvider::Execution(seen.provider_process),
        })
    };
    let shell = |record: &HostedExecution, _: &HerdrLaunchEndpoint| {
        Some(PaneReading::Present {
            root: test_support::expected(&record.execution_nonce, 100).root,
            provider: PaneProvider::Exited,
        })
    };
    let prepare = |read: fn(&HostedExecution, &HerdrLaunchEndpoint) -> Option<PaneReading>| {
        available(&pool, &owner, &endpoint, None, read)
    };
    assert!(
        available(&pool, &owner, &endpoint, Some("another"), shell)
            .await
            .is_err()
    );
    for read in [
        live as fn(&HostedExecution, &HerdrLaunchEndpoint) -> Option<PaneReading>,
        |_, _| Some(PaneReading::Unreadable("offline".into())),
    ] {
        assert!(prepare(read).await.is_err());
        assert!(
            matches!(load_hosted_execution_pg(&pool, lookup(&owner, identity)).await,
            HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(r)
                if r.state == HostedState::Pending && r.execution_nonce == first.simple().to_string()))
        );
    }
    assert_eq!(host.0.load(Ordering::SeqCst), 1);
    let row = prepare(shell).await.unwrap();
    assert!(
        matches!(row.record, HostedRecord::Known(r) if r.state == HostedState::Retired && r.execution_nonce == first.simple().to_string())
    );
    let next = Uuid::new_v4();
    launch(next).await.unwrap();
    assert!(
        matches!(load_hosted_execution_pg(&pool, lookup(&owner, identity)).await,
        HostedLookup::Found(row) if matches!(&row.record, HostedRecord::Known(r)
            if r.state == HostedState::Bound && r.execution_nonce == next.simple().to_string()))
    );
    assert_eq!(host.0.load(Ordering::SeqCst), 2);
}
