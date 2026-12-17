//! Recovery relays on a channel whose TUI body O posts: only the body-free marker is shown,
//! a captured range is consumed without a send, and no delivery evidence is written.

use super::completion_delivery::{
    RECOVERY_NEUTRAL_NOTICE, relay_captured_recovery_terminal_notice, relay_recovery_body_notice,
    relay_recovery_body_to_placeholder,
};
use super::o_cut_recorder::{start, start_watching};
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids;
use crate::services::discord::turn_finalizer::tests::with_isolated_runtime_root;
use crate::services::tui_o::cutover::test_override::force_channels;
use crate::test_support::wait::{WAIT_CAP, poll_within};

const BODY: &str = "ADK-A14B-recovered-body";

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn codex_idle_partial_requires_pinned_body() {
    use super::restore_inflight::ready_without_output_fixture_tests::Fixture;
    use crate::services::discord::outbound::delivery_record as dr;
    use crate::services::discord::queue_io::input_owner::{
        admission::{self, Admission, AdmissionTicket},
        drive,
    };
    use crate::services::turn_orchestrator::PendingQueueItem;

    let root = crate::config::TestRuntimeRootGuard::new();
    let _unowned = force_channels(&[]);
    let provider = ProviderKind::Codex;
    let channel = ChannelId::new(9_425_016);
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    let ports = &mut Arc::get_mut(&mut shared).unwrap().router_ports;
    ports.owner_wake = |_, _| {};
    ports.capture_dormant_partial = |shared, row, _| {
        Box::pin(async move {
            let actor = mailbox_snapshot(shared, ChannelId::new(row.channel_id))
                .await
                .cancel_token?;
            Some(inflight::synthetic_claim::DormantSyntheticClaim {
                row: row.clone(),
                actor,
                _lease: None,
                _serial: Some(Arc::new(tokio::sync::Mutex::new(())).lock_owned().await),
            })
        })
    };
    let mut fixture = Fixture::with_root(channel.get(), root.path(), shared.clone());
    let tmux = provider.build_tmux_session_name("idle-captured-9425016");
    let output = std::fs::canonicalize(fixture.state.output_path.as_ref().unwrap()).unwrap();
    let line = serde_json::json!({"type":"result","subtype":"success","result":BODY});
    std::fs::write(&output, format!("{line}\n")).unwrap();
    let generation =
        crate::services::tmux_common::spawn_markers::stamp_session_generation_marker(&tmux)
            .unwrap();
    let state = &mut fixture.state;
    state.provider = provider.as_str().into();
    state.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    state.tmux_session_name = Some(tmux.clone());
    state.turn_nonce = Some("idle-codex".into());
    state.output_path = Some(output.display().to_string());
    state.last_offset = std::fs::metadata(&output).unwrap().len();
    state.full_response = extract_response_from_output(output.to_str().unwrap(), 0);
    state.response_sent_offset = 0;
    state.tui_terminal_generation_mtime_ns = Some(generation);
    crate::services::codex_tui::session::write_codex_tui_rollout_marker_with_start_offset(
        &tmux,
        &output,
        state.session_id.as_deref(),
        Some(0),
    )
    .unwrap();
    fixture.claim().await;
    let row = fixture.load().unwrap();
    assert_eq!(row.full_response, BODY);
    assert!(!row.requires_pinned_terminal_recovery());
    let mailbox = shared.mailbox(channel);
    let persistence = queue_persistence_context(&shared, &provider, channel);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let original: PendingQueueItem = serde_json::from_value(serde_json::json!({
        "author_id": 7, "message_id": 9425017, "channel_id": channel.get(),
        "source_message_ids": [9425017], "queued_generation": 1, "text": "next original",
    }))
    .unwrap();
    let ticket = AdmissionTicket::new();
    assert_eq!(
        admission::admit(&mailbox, &original, ticket.clone()).await,
        Admission::Accepted(ticket.clone())
    );

    let discord = start(channel.get()).await;
    let gateway = DiscordGateway::new(discord.http.clone(), shared.clone(), provider.clone(), None);
    let recover = || {
        recover_idle_partial_response_from_ready_source(
            &discord.http,
            &shared,
            &row,
            &output,
            &gateway,
        )
    };
    let recovered = Box::pin(recover()).await;
    let writes = || {
        discord
            .calls()
            .into_iter()
            .filter(|call| call.route.starts_with("POST ") || call.route.starts_with("PATCH "))
            .collect::<Vec<_>>()
    };
    assert!(writes().is_empty(), "{:?}", writes());
    assert!(!recovered);
    assert_eq!(fixture.load().unwrap().save_generation, row.save_generation);
    assert!(mailbox.v2_holds_source(original.message_id).await.unwrap());

    let source = dr::ExactJsonlSourceIdentity {
        provider: row.provider.clone(),
        tmux_session_name: tmux,
        turn_nonce: row.turn_nonce.clone().unwrap(),
        range: (0, row.last_offset),
        generation_mtime_ns: row.tui_terminal_generation_mtime_ns.unwrap(),
        offset_authority_channel_id: row.delivery_record_owner_channel_id(),
        delivery_channel_id: row.channel_id,
    };
    dr::record_current_pinned_delivery(&source, 9_425_018).unwrap();
    assert!(Box::pin(recover()).await);
    assert!(writes().is_empty(), "{:?}", writes());
    assert!(fixture.load().is_none());
    assert!(
        mailbox_snapshot(&shared, channel)
            .await
            .cancel_token
            .is_none()
    );
    let restarted = crate::services::discord::make_shared_data_for_tests();
    let restored = restarted.mailbox(channel);
    assert!(
        restored
            .v2_adopt_kept_file(&persistence, channel)
            .await
            .unwrap()
    );
    let front = drive::grant_stalled_for_tests(restored, channel.get())
        .await
        .unwrap();
    assert_eq!(front.1.message_id, original.message_id);
    assert_eq!(front.1.text, original.text);
    assert_eq!(front.1.source_message_ids, original.source_message_ids);
}

fn recovery_state(
    channel: u64,
    current_msg_id: u64,
    kind: impl Into<Option<RuntimeHandoffKind>>,
) -> inflight::InflightTurnState {
    let mut state = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        channel + 1,
        current_msg_id,
        "prompt".to_string(),
        None,
        Some(format!("AgentDesk-claude-o-cut-{channel}")),
        None,
        None,
        64,
    );
    state.full_response = BODY.to_string();
    state.runtime_kind = kind.into();
    state.turn_nonce = Some(format!("restart-{channel}"));
    state.born_generation = 41;
    state
}

fn no_delivery_record(provider: &ProviderKind, channel: u64) -> bool {
    super::super::outbound::delivery_record::delivery_record_path(provider, channel)
        .is_none_or(|path| !path.exists())
}

async fn assert_notice_without_body_evidence(
    recorder: &super::o_cut_recorder::DiscordRecorder,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    expected: Vec<String>,
) {
    let contents = poll_within(
        async || {
            let contents = recorder.contents();
            (contents.len() >= expected.len())
                .then_some(contents)
                .ok_or_else(|| "notice has not reached Discord".to_string())
        },
        WAIT_CAP,
        "restart notice",
    )
    .await
    .unwrap();
    assert_eq!(contents, expected);
    assert!(no_delivery_record(provider, state.channel_id));
    assert!(!settled_user_msg_ids(provider, state.channel_id).contains(&state.user_msg_id));
}

#[tokio::test(flavor = "current_thread")]
async fn i8372_process_restart_rechecks_thread_before_relay_pg() {
    use crate::services::message_outbox::{
        OutboxEnqueueOutcome, OutboxMessage, enqueue_outbox_pg_with_exact_origin,
    };
    use crate::services::tui_o::cutover::{
        boot_snapshot, install_channel_lookup, record_thread_child,
        test_override::force_channel_lookups,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    with_isolated_runtime_root(|| async move {
        const PARENT: u64 = 8_372_601;
        const CHILD: u64 = 8_372_602;
        const NONCE: &str = "routine-process-recovery";
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "i8372_restart",
            "routine process recovery delivery",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let recorder = start(CHILD).await;
        let mut state = recovery_state(CHILD, 0, None);
        state.tmux_session_name = None;
        state.channel_name = Some("parent-display-name".to_owned());
        state.turn_nonce = Some(NONCE.into());
        state.born_generation = 41;
        let path = inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            CHILD,
        );
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut wire = serde_json::to_value(&state).unwrap();
        wire["runtime_kind"] = serde_json::json!("process_backend");
        wire["routine_presentation"] = serde_json::json!({"process_thread": {
            "parent_channel_id": PARENT, "channel_id": CHILD, "provider": "claude",
            "turn_nonce": NONCE,
        }});

        let dedupe_key = format!(
            "headless_delivery:v2|p=6:claude|c={CHILD}|u={}|g={}",
            state.user_msg_id, state.born_generation,
        );
        let target = format!("channel:{CHILD}");
        let seeded = enqueue_outbox_pg_with_exact_origin(
            &pool,
            OutboxMessage {
                target: &target,
                content: BODY,
                bot: "claude",
                source: "headless_turn",
                reason_code: Some("headless.delivery"),
                session_key: None,
            },
            &dedupe_key,
            None,
            None,
            None,
            Some(NONCE),
        )
        .await
        .unwrap();
        let OutboxEnqueueOutcome::Enqueued { id: sent_id } = seeded else {
            panic!("expected one seeded recovery delivery, got {seeded:?}");
        };
        let updated =
            sqlx::query("UPDATE message_outbox SET status='sent', sent_at=NOW() WHERE id=$1")
                .bind(sent_id)
                .execute(&pool)
                .await
                .unwrap();
        assert_eq!(updated.rows_affected(), 1);

        let thread: serenity::GuildChannel = serde_json::from_value(serde_json::json!({
            "id": CHILD.to_string(), "parent_id": PARENT.to_string(),
            "type": 11, "name": "routine results",
        }))
        .unwrap();
        let _lookups = force_channel_lookups();
        let reads = Arc::new(AtomicUsize::new(0));
        let (checked_thread, count) = (thread.clone(), reads.clone());
        install_channel_lookup(
            "claude",
            Arc::new(move |channel| {
                assert_eq!(channel, CHILD);
                count.fetch_add(1, Ordering::SeqCst);
                let found = checked_thread.clone();
                Box::pin(async move { Ok(Some(found)) })
            }),
        );

        let load = |wire: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_vec(wire).unwrap()).unwrap();
            inflight::load_inflight_state_read_only(&ProviderKind::Claude, CHILD).unwrap()
        };
        {
            let _boot = force_channels(&[(PARENT, RuntimeHandoffKind::ClaudeTui)]);
            assert!(boot_snapshot().unwrap().child(CHILD).is_none());
            let restored = load(&wire);
            assert_eq!(
                relay_recovery_body_notice(
                    &recorder.http,
                    &shared,
                    &ProviderKind::Claude,
                    &restored,
                    BODY,
                )
                .await,
                RecoveryRelayOutcome::Delivered,
            );
            assert!(
                recorder.calls().is_empty(),
                "sent outbox ACK must prevent a direct repost"
            );
            assert_eq!(
                reads.load(Ordering::SeqCst),
                1,
                "fresh boot must recheck the child"
            );
            assert!(
                recovery_tmux_session_name(&ProviderKind::Claude, &restored).is_none(),
                "a routine thread must not recover the parent display name as a pane"
            );
        }
        {
            let _boot = force_channels(&[(PARENT, RuntimeHandoffKind::ClaudeTui)]);
            let mut foreign = wire.clone();
            foreign["routine_presentation"]["process_thread"]["turn_nonce"] =
                serde_json::json!("another episode");
            let restored = load(&foreign);
            assert_eq!(
                relay_recovery_body_notice(
                    &recorder.http,
                    &shared,
                    &ProviderKind::Claude,
                    &restored,
                    BODY,
                )
                .await,
                RecoveryRelayOutcome::TransientFailure,
                "an invalid pin cannot fall through to an unlisted channel on fresh boot",
            );
        }
        {
            let _boot = force_channels(&[(PARENT, RuntimeHandoffKind::ClaudeTui)]);
            assert!(record_thread_child(&thread, false));
            for kind in [
                serde_json::Value::Null,
                serde_json::json!("future_provider_runtime"),
            ] {
                let mut older = wire.clone();
                older
                    .as_object_mut()
                    .unwrap()
                    .remove("routine_presentation");
                older["runtime_kind"] = kind;
                let restored = load(&older);
                assert_eq!(
                    relay_recovery_body_notice(
                        &recorder.http,
                        &shared,
                        &ProviderKind::Claude,
                        &restored,
                        BODY,
                    )
                    .await,
                    RecoveryRelayOutcome::TransientFailure,
                );
            }
        }
        assert!(recorder.calls().is_empty());
        let surviving = sqlx::query_as::<_, (i64, String)>(
            "SELECT id, status FROM message_outbox WHERE source = 'headless_turn' ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(surviving, vec![(sent_id, "sent".to_string())]);
        db.drop().await;
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn o_delegated_recovery_body_posts_only_the_marker_without_evidence() {
    with_isolated_runtime_root(|| async move {
        #[cfg(unix)]
        use crate::services::discord::queue_io::cancel_backstop_test_support as wakes;
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        #[cfg(unix)]
        {
            Arc::get_mut(&mut shared).unwrap().router_ports.owner_wake = |_, channel| wakes::record_owner_wake(channel);
        }
        let _o = force_channels(&[
            (9_425_001, RuntimeHandoffKind::ClaudeTui),
            (9_425_002, RuntimeHandoffKind::ClaudeTui),
            (9_425_004, RuntimeHandoffKind::ClaudeTui),
        ]);
        for (channel, placeholder, kind, provider) in [
            (
                9_425_001,
                0,
                RuntimeHandoffKind::ClaudeTui,
                ProviderKind::Claude,
            ),
            (
                9_425_002,
                9_425_902,
                RuntimeHandoffKind::ClaudeTui,
                ProviderKind::Claude,
            ),
            (
                9_425_005,
                0,
                RuntimeHandoffKind::CodexTui,
                ProviderKind::Codex,
            ),
        ] {
            let recorder = start(channel).await;
            let mut state = recovery_state(channel, placeholder, kind);
            state.provider = provider.as_str().to_owned();
            let text = stale_inflight_message(&state.full_response);
            let marker = stale_inflight_message("");
            #[cfg(unix)]
            if channel == 9_425_001 {
                use crate::services::discord::queue_io::input_admission::{Admission, AdmissionTicket, admit};
                let id = ChannelId::new(channel);
                let owner = shared.mailbox(id);
                let persistence = queue_persistence_context(&shared, &provider, id);
                owner.v2_ensure_channel(&persistence, id).await.unwrap();
                let next = channel + 100;
                let waiting = serde_json::from_value(serde_json::json!({
                    "author_id": 7, "channel_id": channel, "message_id": next, "source_message_ids": [next],
                    "queued_generation": state.born_generation, "text": "waiting original"
                })).unwrap();
                let ticket = AdmissionTicket::new();
                assert_eq!(admit(&owner, &waiting, ticket.clone()).await, Admission::Accepted(ticket));
                state.input_origin_ids = vec!["origin-cut".into()];
                state.tmux_session_name = None;
                state.recovery_relay_attempts = inflight::RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET - 1;
                inflight::save_inflight_state_create_new(&state).unwrap();
                let pending = runtime_store::runtime_root().unwrap()
                    .join("discord_pending_o_deliveries/claude").join(format!("{channel}.json"));
                let fault = runtime_store::rename_fault::Armed::new(&pending);
                let outcome = relay_recovery_body_notice(&recorder.http, &shared, &provider, &state, &text).await;
                assert_eq!(fault.evidence().1.len(), 1);
                drop(fault);
                dispose_recovery_relay_outcome(&shared, &provider, &state, outcome, false,
                    "recovery_interrupted_tui", "interrupted_tui", BODY, false).await;
                let kept = inflight::load_inflight_state_read_only(&provider, channel);
                assert_eq!(kept.as_ref().map(|r| r.recovery_relay_attempts), Some(state.recovery_relay_attempts),
                    "outcome={outcome:?}, posts={:?}", recorder.contents());
                assert_eq!(outcome, RecoveryRelayOutcome::SettlementPending);
                assert_eq!(wakes::owner_wakes(id), 0);
                assert!(owner.v2_holds_source(next).await.unwrap());
                assert_notice_without_body_evidence(&recorder, &provider, &state, vec![marker.clone()]).await;
                restore_inflight_turns(&recorder.http, &shared, &provider).await;
                assert!(inflight::load_inflight_state_read_only(&provider, channel).is_none());
                let entries: serde_json::Value = serde_json::from_slice(&std::fs::read(pending).unwrap()).unwrap();
                assert_eq!(entries[0]["origins"][0], "origin-cut");
                assert_eq!(recorder.contents(), vec![marker]);
                continue;
            }
            for _ in 0..2 {
                relay_recovery_body_notice(&recorder.http, &shared, &provider, &state, &text).await;
            }
            assert_notice_without_body_evidence(&recorder, &provider, &state, vec![marker]).await;
        }

        {
            let channel = 9_425_003;
            let recorder = start(channel).await;
            let state = recovery_state(channel, 0, RuntimeHandoffKind::LegacyTmuxWrapper);
            let text = stale_inflight_message(&state.full_response);
            assert!(
                relay_recovery_body_notice(
                    &recorder.http,
                    &shared,
                    &ProviderKind::Claude,
                    &state,
                    &text
                )
                .await
                .delivered()
            );
            assert_eq!(recorder.contents(), vec![text]);
            assert!(
                settled_user_msg_ids(&ProviderKind::Claude, channel).contains(&state.user_msg_id)
            );
        }

        let channel = 9_425_004;
        let recorder = start(channel).await;
        let mut state = recovery_state(channel, 0, RuntimeHandoffKind::ClaudeTui);
        state.runtime_kind = None;
        let text = stale_inflight_message(&state.full_response);
        let outcome = relay_recovery_body_notice(
            &recorder.http,
            &shared,
            &ProviderKind::Claude,
            &state,
            &text,
        )
        .await;
        assert_eq!(outcome, RecoveryRelayOutcome::TransientFailure);
        assert!(
            recorder.calls().is_empty(),
            "an unknown kind on a listed channel is held for retry"
        );
    })
    .await;
}

/// W30 leaves a pending adoption intact, even when restart recovery found an answer.
#[tokio::test(flavor = "current_thread")]
async fn only_a_recovered_body_ends_a_pending_adoption() {
    use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
    with_isolated_runtime_root(|| async move {
        const CHANNEL: u64 = 9_425_021;
        let shared = crate::services::discord::make_shared_data_for_tests();
        let _pending = crate::services::tui_o::cutover::test_override::force_candidates(&[(
            CHANNEL,
            RuntimeHandoffKind::ClaudeTui,
        )]);
        let check = BodyCheck::watch(CHANNEL, BODY);
        let state = recovery_state(CHANNEL, 0, RuntimeHandoffKind::ClaudeTui);
        let recorder = start_watching(CHANNEL, check.clone(), false).await;
        let channel = ChannelId::new(CHANNEL);
        relay_recovery_body_to_placeholder(
            &recorder.http,
            &shared,
            &state,
            channel,
            None,
            "",
            None,
        )
        .await;
        assert!(recorder.contents().is_empty());
        check.assert_settled();
        assert_eq!(check.adoption(), Adoption::Pending);

        let text = stale_inflight_message(&state.full_response);
        for _ in 0..2 {
            relay_recovery_body_notice(
                &recorder.http,
                &shared,
                &ProviderKind::Claude,
                &state,
                &text,
            )
            .await;
        }
        assert_notice_without_body_evidence(
            &recorder,
            &ProviderKind::Claude,
            &state,
            vec![stale_inflight_message("")],
        )
        .await;
        check.assert_settled();
        assert_eq!(check.adoption(), Adoption::Pending);
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn o_owned_live_herdr_end_notice_does_not_capture_or_commit_pg() {
    use crate::services::discord::outbound::completed_turn_ledger::o_pending;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
    let provider = ProviderKind::Claude;
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 41;
    let cases = [(9_425_034, false), (9_425_035, true)];
    let kind = RuntimeHandoffKind::ClaudeTui;
    let _owned = force_channels(&cases.map(|(id, _)| (id, kind)));
    let mut observed = Vec::new();

    for (id, silent) in cases {
        let recorder = start(id).await;
        let mut state = recovery_state(id, 0, kind);
        state.hosted_execution_nonce = Some("live-herdr-execution".into());
        state.silent_turn = silent;
        state.input_origin_ids = vec![format!("live-end-origin-{id}")];
        assert!(state.output_path.is_none() && state.owes_origin_receipt());
        assert_eq!(o_pending::requires_delivery_context(&state), !silent);
        let outcome = relay_recovery_body_to_placeholder(
            &recorder.http,
            &shared,
            &state,
            ChannelId::new(id),
            None,
            state_extractors::RecoveryPayload::LiveExecutionEnded,
            None,
        )
        .await;
        assert_eq!(outcome, RecoveryRelayOutcome::Delivered);
        assert_eq!(recorder.contents().len(), 1);
        let committed = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM turns WHERE turn_id = $1 AND terminal_outcome IS NOT NULL)",
        )
        .bind(crate::db::turns::discord_turn_id(id, state.user_msg_id))
        .fetch_one(&pool)
        .await
        .unwrap();
        observed.push((o_pending::no_pending(&provider, id), committed));
    }

    assert_eq!(observed, [(true, false), (true, false)]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn o_delegated_captured_recovery_range_is_consumed_without_send() {
    with_isolated_runtime_root(|| async move {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let _o = force_channels(&[(9_425_011, RuntimeHandoffKind::ClaudeTui)]);
        let channel = 9_425_011;
        let recorder = start(channel).await;
        let state = recovery_state(channel, 0, RuntimeHandoffKind::ClaudeTui);
        #[cfg(unix)]
        {
            let pending = runtime_store::runtime_root()
                .unwrap()
                .join("discord_pending_o_deliveries/claude")
                .join(format!("{channel}.json"));
            let fault = runtime_store::rename_fault::Armed::new(&pending);
            let outcome = relay_recovery_body_to_placeholder(
                &recorder.http,
                &shared,
                &state,
                ChannelId::new(channel),
                None,
                state_extractors::RecoveryPayload::Interrupted(&stale_inflight_message("")),
                None,
            )
            .await;
            assert_eq!(fault.evidence().1.len(), 1);
            assert_eq!(outcome, RecoveryRelayOutcome::SettlementPending);
            assert!(recorder.calls().is_empty());
        }
        let delivery = relay_captured_recovery_terminal_notice(
            &recorder.http,
            &shared,
            &ProviderKind::Claude,
            &state,
            BODY,
        )
        .await;
        assert_eq!(delivery.outcome, RecoveryRelayOutcome::Delivered);
        assert!(
            delivery.pending_anchor.is_none(),
            "no anchor evidence for O's body"
        );
        assert!(
            recorder.calls().is_empty(),
            "no Discord request for O's body"
        );
        assert!(no_delivery_record(&ProviderKind::Claude, channel));
        let outcome = relay_recovery_body_to_placeholder(
            &recorder.http,
            &shared,
            &state,
            ChannelId::new(channel),
            None,
            BODY,
            None,
        )
        .await;
        assert_eq!(outcome, RecoveryRelayOutcome::NoticeOnly);
        assert!(recorder.calls().is_empty());
        assert!(no_delivery_record(&ProviderKind::Claude, channel));

        let interrupted = state_extractors::RecoveryPayload::Interrupted(BODY);
        let outcome = relay_recovery_body_to_placeholder(
            &recorder.http,
            &shared,
            &state,
            ChannelId::new(channel),
            None,
            interrupted,
            None,
        )
        .await;
        assert_eq!(outcome, RecoveryRelayOutcome::NoticeOnly);
        assert_eq!(recorder.contents(), [stale_inflight_message("")]);
        assert!(no_delivery_record(&ProviderKind::Claude, channel));

        let channel = 9_425_012;
        let recorder = start(channel).await;
        let state = recovery_state(channel, 0, RuntimeHandoffKind::LegacyTmuxWrapper);
        relay_captured_recovery_terminal_notice(
            &recorder.http,
            &shared,
            &ProviderKind::Claude,
            &state,
            BODY,
        )
        .await;
        assert!(
            recorder
                .contents()
                .iter()
                .any(|content| content.contains(BODY)),
            "an unlisted channel keeps relaying the captured range"
        );

        // A confirmed TUI row O has not taken never sends its answer: the same restart settlement
        // shows only the bodyless neutral notice and removes the row that holds the next input.
        let provider = ProviderKind::Claude;
        for (channel, kind) in [
            (9_425_013, RuntimeHandoffKind::ClaudeTui),
            (9_425_014, RuntimeHandoffKind::CodexTui),
        ] {
            let recorder = start(channel).await;
            for owned in [false, true] {
                let _o = owned.then(|| force_channels(&[(channel, kind)]));
                inflight::save_inflight_state(&recovery_state(channel, channel + 9, kind)).unwrap();
                let state = inflight::load_inflight_state(&provider, channel).unwrap();
                let (http, shared, row, claude) = (&recorder.http, &shared, &state, &provider);
                let relay = |text: String| async move {
                    relay_captured_recovery_terminal_notice(http, shared, claude, row, &text).await
                };
                let settle = super::idle_captured_response::settle_ready_without_output;
                assert!(settle(&shared, &provider, &state, relay).await);
                let shown = recorder.contents();
                assert!(
                    shown.iter().all(|content| !content.contains(BODY)),
                    "{shown:?}"
                );
                assert_eq!(shown, vec![RECOVERY_NEUTRAL_NOTICE.to_string()]);
                assert!(no_delivery_record(&provider, channel));
                assert!(inflight::load_inflight_state(&provider, channel).is_none());
            }
        }

        // A receipt the database refuses keeps the marked row, the only evidence of its receipt,
        // until the next admission commits it and frees the channel.
        let channel = 9_425_015;
        let blocked = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(50))
            .connect_lazy("postgres://agentdesk@127.0.0.1:1/blocked")
            .unwrap();
        let down = crate::services::discord::make_shared_data_for_tests_with_storage(Some(blocked));
        let recorder = start(channel).await;
        let kind = RuntimeHandoffKind::ClaudeTui;
        inflight::save_inflight_state(&recovery_state(channel, 0, kind)).unwrap();
        let state = inflight::load_inflight_state(&provider, channel).unwrap();
        let (http, sent, row, claude) = (&recorder.http, &shared, &state, &provider);
        let relay = |text: String| async move {
            relay_captured_recovery_terminal_notice(http, sent, claude, row, &text).await
        };
        let settle = super::idle_captured_response::settle_ready_without_output;
        assert_eq!(
            relay(BODY.to_owned()).await.outcome,
            RecoveryRelayOutcome::Delivered
        );
        assert!(settle(&down, &provider, &state, relay).await);
        assert_eq!(recorder.contents(), [RECOVERY_NEUTRAL_NOTICE]);
        let kept = inflight::load_inflight_state(&provider, channel).expect("the marked row stays");
        let failed = crate::db::turns::TerminalOutcome::Failed;
        assert_eq!(
            kept.terminal_receipt.map(|stamp| stamp.outcome),
            Some(failed),
            "relay attempts {}",
            kept.recovery_relay_attempts
        );
        assert!(!kept.terminal_delivery_committed);
        let settle_marked = crate::services::discord::receipt_settle::settle_marked_row;
        assert!(settle_marked(&shared, &provider, channel).await);
        assert!(inflight::load_inflight_state(&provider, channel).is_none());
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_tui_recovery_skips_legacy_reader_pg() {
    use crate::services::discord::host_teardown_gate::test_support::{Stored, seed};
    use crate::services::discord::queue_io::{
        cancel_backstop_test_support as wakes, input_admission,
    };
    use crate::services::discord::turn_bridge::cancel_backstop_test_support::BridgePause;
    use crate::services::session_host::test_support::{
        InjectedLivenessGuard, InjectedPresenceGuard,
    };
    use crate::services::session_host::{HostLiveness, HostPresence, HostSessionRef};
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, QueuePersistenceContext};

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _unlisted = force_channels(&[]);
    let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
    for (id, provider, kind, channel_name) in [
        (
            9_425_031,
            ProviderKind::Claude,
            RuntimeHandoffKind::ClaudeTui,
            "boot-reader",
        ),
        (
            9_425_032,
            ProviderKind::Codex,
            RuntimeHandoffKind::CodexTui,
            "boot-reader-cdx",
        ),
    ] {
        let channel = ChannelId::new(id);
        let mut shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let runtime = Arc::get_mut(&mut shared).unwrap();
        Arc::get_mut(&mut runtime.engine).unwrap().provider = provider.clone();
        runtime.runtime_ports.load_restart_report = |_, _| Default::default();
        runtime.router_ports.owner_wake = |shared, channel| {
            if inflight::load_inflight_state_read_only(&shared.provider, channel.get()).is_none() {
                wakes::record_owner_wake(channel);
            }
        };
        shared.settings.write().await.provider = provider.clone();
        let name = provider.build_tmux_session_name(channel_name);
        let session = HostSessionRef::tmux(&name);
        let _present = InjectedPresenceGuard::set(session, HostPresence::Present);
        let _ended = InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent);
        let key = super::super::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &provider,
            &name,
        );
        seed(&pool, &key, &name, id, Stored::Legacy).await;

        let transcript = tempfile::NamedTempFile::new().unwrap();
        let partial = serde_json::json!({
            "type": "assistant", "message": {"content": [{"type": "text", "text": BODY}]}
        });
        std::fs::write(transcript.path(), format!("{partial}\n")).unwrap();
        let mut row = recovery_state(id, 0, kind);
        row.provider = provider.as_str().to_owned();
        row.tmux_session_name = Some(name.clone());
        row.channel_name = Some(channel_name.to_owned());
        row.session_key = Some(key);
        row.output_path = Some(transcript.path().display().to_string());
        row.last_offset = 0;
        inflight::save_inflight_state_create_new(&row).unwrap();

        let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
        let next = id + 2;
        let input = serde_json::from_value(serde_json::json!({
            "author_id": 7, "channel_id": id, "message_id": next, "source_message_ids": [next],
            "queued_generation": row.born_generation, "text": "next turn"
        }))
        .unwrap();
        let ticket = input_admission::AdmissionTicket::new();
        {
            let before = ChannelMailboxRegistry::default();
            let owner = before.handle(channel);
            owner
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            assert_eq!(
                input_admission::admit(&owner, &input, ticket.clone()).await,
                input_admission::Admission::Accepted(ticket.clone())
            );
        }
        let owner = shared.mailbox(channel);
        assert!(
            owner
                .v2_adopt_kept_file(&persistence, channel)
                .await
                .unwrap()
        );
        let recorder = start(id).await;
        let _bridge = BridgePause::install(channel);
        restore_inflight_turns(&recorder.http, &shared, &provider).await;
        let snapshot = mailbox_snapshot(&shared, channel).await;
        assert!(
            !snapshot
                .cancel_token
                .is_some_and(|token| token.native_stop.has_live_bridge()),
            "boot started the legacy reader and bridge for {provider:?}"
        );
        assert!(inflight::load_inflight_state_read_only(&provider, id).is_none());
        assert!(!owner.has_active_turn().await.unwrap());
        restore_inflight_turns(&recorder.http, &shared, &provider).await;
        assert_notice_without_body_evidence(
            &recorder,
            &provider,
            &row,
            vec![stale_inflight_message("")],
        )
        .await;
        poll_within(
            async || {
                (wakes::owner_wakes(channel) > 0)
                    .then_some(())
                    .ok_or_else(|| "no wake after row removal".into())
            },
            WAIT_CAP,
            "next input wake",
        )
        .await
        .unwrap();
        assert!(owner.v2_holds_source(next).await.unwrap());
        assert_eq!(
            input_admission::exact_turn(&owner, &ticket, &input)
                .await
                .unwrap(),
            input_admission::TurnBind::NotArmed
        );
    }
    drop(_unlisted);
    let id = 9_425_033;
    let provider = ProviderKind::Claude;
    let _o = force_channels(&[(id, RuntimeHandoffKind::ClaudeTui)]);
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .runtime_ports
        .load_restart_report = |_, _| Default::default();
    let mut row = recovery_state(id, 0, RuntimeHandoffKind::ClaudeTui);
    row.tmux_session_name = None;
    row.input_origin_ids = vec!["origin-missing-pane".into()];
    row.recovery_relay_attempts = inflight::RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET - 1;
    inflight::save_inflight_state_create_new(&row).unwrap();
    let recorder = start(id).await;
    let pending = runtime_store::runtime_root()
        .unwrap()
        .join("discord_pending_o_deliveries/claude")
        .join(format!("{id}.json"));
    let fault = runtime_store::rename_fault::Armed::new(&pending);
    let (rows, mut boot) =
        receipt_settle::settle_boot(&shared, inflight::load_inflight_states(&provider)).await;
    restore_inflight::restore_inflight_states(&recorder.http, &shared, &provider, rows, &mut boot)
        .await;
    assert_eq!(fault.evidence().1.len(), 1);
    drop(fault);
    let kept = inflight::load_inflight_state_read_only(&provider, id).unwrap();
    dispose_recovery_relay_outcome(
        &shared,
        &provider,
        &kept,
        RecoveryRelayOutcome::TransientFailure,
        false,
        "recovery_missing_tmux",
        "missing_tmux",
        "",
        true,
    )
    .await;
    assert!(inflight::load_inflight_state_read_only(&provider, id).is_none());
    boot.settle_cleared(&shared, &provider).await;
    let failed = sqlx::query_scalar::<_, Vec<String>>(
        "SELECT consumed_origin_ids FROM turns WHERE turn_id=$1 AND terminal_outcome='failed'",
    )
    .bind(crate::db::turns::discord_turn_id(id, row.user_msg_id))
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(failed, Some(row.input_origin_ids));
    pool.close().await;
    db.drop().await;
}
