//! Confirmed absence ends a working-turn watch; an observation without context is never watched.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedObservation, HostedOwner, HostedState, SourceRef,
};
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::turn_host::{HerdrRefusal, HerdrTurnPlan};
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use poise::serenity_prelude::{MessageId, UserId};

#[tokio::test]
async fn an_observation_without_a_context_has_no_working_turn_watch() {
    let host = TurnHost::Refused(HerdrRefusal::OWriterNotReady);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(ChannelId::new(8212203));
    assert!(
        recoverable_probe(
            &host,
            &BusyObservation::only(BusyState::Held),
            None,
            &mailbox,
            None
        )
        .is_none()
    );
}

#[tokio::test]
async fn a_confirmed_missing_working_pane_ends_its_watch_without_dropping_the_front() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = ChannelId::new(8212002);
    let logical = "AgentDesk-claude-missing-probe";
    let nonce = "0123456789abcdef0123456789abcdef";
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    rig.run_provider(&rig.context(nonce), false);
    rig.show_panes(&[PANE]);
    let marker = crate::services::tmux_common::session_temp_path(logical, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, "herdr").unwrap();
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "fixture".into(),
        channel_id: channel.get().to_string(),
        logical_key: logical.into(),
        owner_node: NODE.into(),
        runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
    };
    let record = HostedExecution {
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: nonce.into(),
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(rig.expected(nonce)),
        source_ref: SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: owner.provider.clone(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner,
    };
    let plan = HerdrTurnPlan {
        endpoint: HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        },
        row: Some(HostedObservation::known_fixture(record)),
        bootstrap: false,
    };
    let target = claude_handoff::bound_herdr(&plan).unwrap();
    let observation = crate::services::claude_tui::host_input::busy::observe_herdr(
        (channel.get(), logical, nonce),
        target,
        |_| false,
    );
    let host = TurnHost::Herdr(Box::new(plan));
    rig.show_panes(&[]);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(channel);
    mailbox
        .v2_adopt(
            crate::config::runtime_root()
                .unwrap()
                .join("runtime/working-probe.json"),
            "probe".into(),
        )
        .await
        .unwrap();
    let item:PendingQueueItem = serde_json::from_value(json!({"author_id":7,"message_id":1,"channel_id":channel.get(),"text":"working followup","queued_generation":1})).unwrap();
    mailbox
        .v2_admit_ticket(item, "working-probe".into())
        .await
        .unwrap();
    let idle_front = mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().front().unwrap()))
        .await
        .unwrap();
    let closed = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture@127.0.0.1:1/unavailable")
        .unwrap();
    closed.close().await;
    assert!(closed.is_closed());
    for pool in [None, Some(&closed)] {
        let mut idle_probe =
            recoverable_probe(&host, &observation, pool, &mailbox, Some(&idle_front)).expect(
                "a captured Missing execution can request judgement without database availability",
            );
        assert_eq!(
            tokio::task::spawn_blocking(move || idle_probe())
                .await
                .unwrap(),
            Screen::Ready,
            "an absent or closed database must not turn proven Missing into permanent Keep"
        );
        assert_eq!(mailbox.has_active_turn().await, Ok(false));
        let after = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front().unwrap()))
            .await
            .unwrap();
        assert!(same_front(&idle_front, Some(&after)));
        assert_eq!(
            serde_json::to_value(&after.1).unwrap(),
            serde_json::to_value(&idle_front.1).unwrap(),
            "the probe requests judgement but never disposes the original"
        );
    }
    mailbox
        .restore_active_turn(
            std::sync::Arc::new(CancelToken::new()),
            UserId::new(7),
            MessageId::new(2),
        )
        .await;
    let front = mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().front().unwrap()))
        .await
        .unwrap();
    let probe = recoverable_probe(&host, &observation, None, &mailbox, Some(&front))
        .expect("a concrete target has a probe");
    let drive = std::sync::Arc::new(Drive {
        notice: None,
        mailbox: mailbox.clone(),
        channel: channel.get(),
        handoff: std::sync::Arc::new(|_| {
            Box::pin(async { panic!("a dead pane must not wake the drive") })
        }),
        settled: None,
    });
    held_watch::arm(channel.get(), probe);
    let (_, observed) = held_watch::watch_observed(drive, 1);
    let observed = tokio::time::timeout(std::time::Duration::from_secs(5), observed)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(observed.verdict, held_watch::Verdict::End);
    assert_eq!(mailbox.has_active_turn().await, Ok(true));
    assert!(
        mailbox
            .v2_request(|s| Ok(s.as_ref().unwrap().front().is_some()))
            .await
            .unwrap()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_resolved_bound_herdr_input_without_a_probe_records_readiness_due_pg() {
    readiness_at_resolved_host(true).await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_unknown_hosted_record_is_refused_before_readiness_hold_pg() {
    readiness_at_resolved_host(false).await;
}

async fn readiness_at_resolved_host(bound: bool) {
    const KEY: &str = "claude/discord_0123456789abcdef/mac-mini:held-no-probe";
    let root = crate::config::TestRuntimeRootGuard::new();
    let channel = ChannelId::new(if bound { 84591201 } else { 84591202 });
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let logical = "held-no-probe";
    let _switch =
        crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel.get());
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-mini"),
        &[(channel.get(), "mac-mini")],
    );
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(root.path().join("no-stop-file")),
        ),
    );
    let _writer = crate::services::herdr_launch::force_writer_accepts(Some(true));
    let (store, era) =
        crate::services::herdr_launch::o_store_for_test(root.path(), &[channel.get()]);
    store
        .open_channel(&era, channel.get())
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(1)
        .unwrap();
    let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[(
        channel.get(),
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )]);
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut owner = crate::db::dispatched_sessions::hosted_execution::test_support::owner(
        &channel.get().to_string(),
    );
    owner.discord_token_hash = shared.token_hash.clone();
    owner.owner_node = "mac-mini".into();
    owner.logical_key = logical.into();
    owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    let record = crate::db::dispatched_sessions::hosted_execution::test_support::record(
        &owner,
        "held-no-probe-nonce",
        HostedState::Bound,
    );
    let raw = if bound {
        serde_json::to_value(record).unwrap()
    } else {
        json!({"schema":99})
    };
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash,
                               channel_id, hosted_execution)
         VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
    )
    .bind(KEY)
    .bind(&shared.token_hash)
    .bind(channel.get().to_string())
    .bind(raw)
    .execute(&pool)
    .await
    .unwrap();
    let host = crate::services::turn_host::for_turn(
        Some(&pool),
        &ProviderKind::Claude,
        channel.get(),
        Some(KEY),
    )
    .await;
    if bound {
        assert!(matches!(&host, TurnHost::Herdr(plan)
            if matches!(plan.row.as_ref().map(|row| &row.record),
                Some(crate::db::dispatched_sessions::hosted_execution::HostedRecord::Known(record))
                    if record.state == HostedState::Bound)));
    } else {
        assert!(matches!(
            &host,
            TurnHost::Refused(HerdrRefusal::HostedRowUnreadable { .. })
        ));
    }
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_adopt(
            crate::config::runtime_root()
                .unwrap()
                .join(format!("runtime/t12-{}.json", channel.get())),
            "t12".into(),
        )
        .await
        .unwrap();
    let original = serde_json::from_value(json!({
        "author_id":7,"message_id":channel.get()+100,"channel_id":channel.get(),
        "text":"before first key","queued_generation":1
    }))
    .unwrap();
    mailbox
        .v2_admit_ticket(original, "t12".into())
        .await
        .unwrap();
    let front = mailbox
        .v2_request(|s| Ok(s.as_ref().unwrap().front().unwrap()))
        .await
        .unwrap();
    // The row survives host selection but the old recorded endpoint supplies no gated target.
    let observed = claude_handoff::observe_busy(channel.get(), logical, &host, &shared.token_hash);
    assert_eq!(
        observed.state(),
        if bound {
            BusyState::Held
        } else {
            BusyState::Idle
        }
    );
    assert!(recoverable_probe(&host, &observed, None, &mailbox, Some(&front)).is_none());
    assert!(
        running(
            Some(&shared),
            &mailbox,
            (&ProviderKind::Claude, InputOrigin::Discord),
            (channel.get(), logical, &host),
            &front,
        )
        .await
        .is_err()
    );
    mailbox
        .v2_request(move |s| {
            let owner = s.as_mut().unwrap();
            assert!(same_front(&front, owner.front().as_ref()));
            if bound {
                let hold = owner
                    .front_hold()
                    .expect("a readiness hold does not require a probe")
                    .clone();
                // The hold's due is its 10-minute cap.
                assert_eq!(hold.due_at_ms - hold.started_at_ms, 600_000);
                assert_eq!(owner.deadline_due(), Some(hold.due_at_ms));
                // Its delay notices are: 30 s and 2 min, each once; by 11 min the cap retained it.
                let start = hold.started_at_ms;
                assert_eq!(owner.settle_due(), Some(start + 30_000));
                let mut told = Vec::new();
                for at in [30_000, 120_000, 660_000] {
                    if let Some(claimed) = owner.claim_hold_notice(start + at)? {
                        owner.finish_hold_notice(&claimed, Some(9_001))?;
                        told.push(claimed.stage);
                    }
                }
                assert_eq!(told, [1, 2]);
                owner.tick(start + 660_000)?;
                assert!(owner.front().is_none() && owner.snapshot.retained_inputs.len() == 1);
            } else {
                assert!(owner.front_hold().is_none());
                assert!(owner.settle_due().is_none());
            }
            Ok(())
        })
        .await
        .unwrap();
    pool.close().await;
    db.drop().await;
}
