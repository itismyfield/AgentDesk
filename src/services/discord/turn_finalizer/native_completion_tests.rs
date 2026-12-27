use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::turn_finalizer::native_effects::{
    NativeEffectPorts, capture_evidence,
};
use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_terminal::read_probe::after_next_read;
use crate::services::tui_o::writer::input_facts::native::Evidence;
use serde_json::json;
use sqlx::PgPool;
use std::path::PathBuf;

mod work_dispatch {
    use super::*;
    use crate::services::discord::turn_view_reconciler::TurnViewTarget;
    use poise::serenity_prelude::MessageId;

    pub(super) async fn queued_view(
        shared: &Arc<SharedData>,
        channel: u64,
        message: u64,
        generation: u64,
    ) -> TurnViewTarget {
        let target =
            TurnViewTarget::intake_user_message(ChannelId::new(channel), MessageId::new(message));
        let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
        assert!(
            crate::services::discord::turn_view_reconciler::note_intake_queue_marker_added(
                shared,
                &http,
                target.channel_id,
                target.message_id,
                generation,
                '📬',
                "fixture",
            )
            .await
        );
        assert!(
            shared
                .turn_view_reconciler
                .ops()
                .iter()
                .any(|op| { op.target == target && op.emoji == '📬' && op.add })
        );
        target
    }

    #[tokio::test]
    async fn native_classifier_cleanup_retries_after_restart_but_never_clears_a_successor() {
        let fixture = CompletionFixture::new().await;
        for case in [
            "reboot",
            "successor",
            "same-generation-successor",
            "observe",
            "large",
            "original",
        ] {
            refusal_case(&fixture, case).await;
        }
        fixture.close().await;
    }

    async fn refusal_case(fixture: &CompletionFixture, case: &str) {
        use super::super::{
            native_redesign_red::r3_boot,
            terminal::{effect_fixture, exact_member},
        };
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::discord::turn_finalizer::native_effects::{
            NativeEffectPorts, capture_evidence,
        };
        use crate::services::tui_o::cutover::test_override::force_channels;
        use crate::services::turn_orchestrator::native_settlement::{self as owner, EffectReason};

        use crate::services::discord::turn_view_reconciler::{
            TurnViewDelivery, TurnViewReconciler, note_intake_turn_started_current,
        };
        let observe = case == "observe";
        let reboot = matches!(case, "reboot" | "successor" | "same-generation-successor");
        let generation = if case == "original" || reboot { 1 } else { 2 };
        let offset = match case {
            "reboot" => 30,
            "successor" => 40,
            "same-generation-successor" => 50,
            "large" => 60,
            _ => 10 * (generation - 1 + u64::from(observe)),
        };
        let channel = 1_430_000_000_000_008_748 + offset;
        let _owned = force_channels(&[(channel, ClaudeTui)]);
        let runtime = fixture._runtime.path().canonicalize().unwrap();
        let mut shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, generation);
        if reboot {
            Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
                TurnViewReconciler::with_test_deliveries(vec![
                    TurnViewDelivery::Delivered,
                    TurnViewDelivery::Failed,
                ]);
        }
        let (mut f, id, owner) = effect_fixture(
        &shared,
        &fixture.root.join(format!("refusal-{case}.json")),
        channel,
        !observe,
        json!({"host":"herdr_core","owner":"fixture-pane","root":runtime,"execution_nonce":"incarnation-1"}),
    ).await;
        if observe {
            f.ticket.owning_episode = Some(crate::domain::human_input::native_source::Episode {
                user_message_id: channel + 2,
                generation,
                turn_nonce: "unrelated-live-primary".into(),
                extra: Default::default(),
            });
        }
        let (key, actor) = b2b_active(&f, &shared).await;
        if observe {
            f.ticket.owning_episode = None;
        }
        let original = f.ticket.key.primary().unwrap();
        let queued = f.ticket.key.queued_generation().unwrap();
        let target = if reboot {
            let message = MessageId::new(key.user_msg_id);
            let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
            assert!(
                note_intake_turn_started_current(
                    &shared,
                    &http,
                    key.channel_id,
                    message,
                    "fixture"
                )
                .await
            );
            TurnViewTarget::intake_user_message(key.channel_id, message)
        } else {
            queued_view(&shared, channel, original, queued).await
        };
        let member = format!(
            "{}\n",
            json!({
                "type":"user","uuid":"own","sessionId":"native","message":{"role":"user","content":"한국어 원본 입력"}
            })
        );
        let refusal = format!(
            "{}\n",
            json!({
                "type":"system","subtype":"model_refusal_no_fallback","uuid":"blocked","sessionId":"native",
                "isSidechain":false,"content":"","refusedUserMessageUuid":"own"
            })
        );
        let opening = member.len() as u64;
        let between = if case == "large" {
            format!(
                "{}\n",
                json!({"type":"progress","detail":"x".repeat(1 << 20)})
            )
            .repeat(17)
        } else {
            String::new()
        };
        let refusal_start = opening + between.len() as u64;
        let end = refusal_start + refusal.len() as u64;
        std::fs::write(
            &f.ticket.source.as_ref().unwrap().transcript,
            member + &between + &refusal,
        )
        .unwrap();
        let evidence = Evidence::completed_for_test(
            id.namespace.clone(),
            f.ticket.clone(),
            opening,
            (opening, refusal_start, end),
            "own".into(),
            Disposition::Cancelled,
        );
        exact_member(&owner, &id, &f, opening, end).await;
        let mut store = owner.lock().await;
        let waiting = owner::AttemptId {
            namespace: id.namespace.clone(),
            key: "waiting-after-refusal".into(),
        };
        let epoch = store.settlement().epoch();
        store
            .apply(
                epoch,
                owner::SettlementEvent::Plan {
                    attempt: waiting.clone(),
                    ticket: owner::Ticket {
                        input: original + 1,
                        generation: 1,
                    },
                    frame: owner::Frame {
                        hash: owner::FrameHash::Sha256([3; 32]),
                        offset: 0,
                    },
                    attribution: None,
                },
            )
            .unwrap();
        store.wait_commit().unwrap();
        let capture = |range| {
            capture_evidence(
                store.settlement().attempt(&id).unwrap(),
                &id,
                &evidence,
                range,
                None,
                true,
            )
        };
        assert!(capture(Some([refusal_start + 1, end])).is_err());
        let mut failed = evidence.clone();
        failed.disposition = Disposition::Failed;
        let (_, failed) = capture_evidence(
            store.settlement().attempt(&id).unwrap(),
            &id,
            &failed,
            Some([refusal_start, end]),
            None,
            true,
        )
        .expect("a refusal after an error row still closes as a refusal");
        assert!(matches!(
            failed.reason,
            EffectReason::ClassifierRefused { .. }
        ));
        if case == "large" {
            let path = f.ticket.source.as_ref().unwrap().transcript.clone();
            let _grown = after_next_read(move |_| append(&path, "later row"));
            assert!(matches!(
                capture(None).unwrap().1.reason,
                EffectReason::ClassifierRefused { .. }
            ));
        }
        if case == "original" {
            let path = &f.ticket.source.as_ref().unwrap().transcript;
            let exact = std::fs::read_to_string(path).unwrap();
            for foreign in [
                exact.replace(
                    r#""refusedUserMessageUuid":"own""#,
                    r#""refusedUserMessageUuid":"old""#,
                ),
                exact.replace(r#""isSidechain":false"#, r#""isSidechain":true "#),
            ] {
                assert_ne!(foreign, exact);
                assert_eq!(foreign.len(), exact.len());
                std::fs::write(path, foreign).unwrap();
                assert!(capture(Some([refusal_start, end])).is_err());
            }
            std::fs::write(path, exact).unwrap();
        }
        let (command, mut capture) = capture(Some([refusal_start, end])).unwrap();
        crate::services::discord::turn_finalizer::native_effects::pin_classifier_view_for_tests(
            &shared,
            &mut capture,
        )
        .await
        .unwrap();
        assert_eq!(
            capture.reason,
            EffectReason::ClassifierRefused {
                notice_key: "own#safety_classifier".into()
            }
        );
        if reboot {
            store
                .publish_effect(id.clone(), command, capture)
                .await
                .unwrap();
            assert!(
                NativeEffectPorts::new(&shared)
                    .dispatch(&mut store, &id)
                    .await
                    .is_err()
            );
            drop(store);
            drop(owner);
            let after = if case == "same-generation-successor" {
                shared
            } else {
                drop(shared);
                r3_boot(&runtime, &fixture.singleton, &fixture.pool, generation + 1)
            };
            let reopened = after
                .restart
                .native_channel_owners
                .get()
                .unwrap()
                .channel(channel)
                .await
                .unwrap();
            if case != "reboot" {
                let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
                assert!(
                    note_intake_turn_started_current(
                        &after,
                        &http,
                        key.channel_id,
                        MessageId::new(key.user_msg_id),
                        "successor"
                    )
                    .await
                );
            }
            let before = after.turn_view_reconciler.ops().len();
            let mut store = reopened.lock().await;
            assert_eq!(
                NativeEffectPorts::new(&after)
                    .dispatch(&mut store, &id)
                    .await
                    .unwrap(),
                Some(owner::EffectStep::CloseRefusal)
            );
            assert!(store.settlement().pending_effects().all(|(attempt, debt)| {
                attempt != &id || debt.next() != Some(owner::EffectStep::CloseRefusal)
            }));
            let ops = after.turn_view_reconciler.ops();
            let mut updates = ops.iter().skip(before).filter(|op| op.target == target);
            assert!(
                !updates.clone().any(|op| op.emoji == '✅' && op.add),
                "{case}"
            );
            assert_eq!(
                updates.any(|op| op.emoji == '⏳' && !op.add),
                case == "reboot",
                "{case}: clear only the refused turn's hourglass"
            );
            return;
        }
        let port = NativeEffectPorts::new(&shared);
        for index in 0..2 {
            store
                .publish_effect(id.clone(), command.clone(), capture.clone())
                .await
                .unwrap();
            if index == 0 {
                assert_eq!(
                    port.dispatch(&mut store, &id).await.unwrap(),
                    Some(owner::EffectStep::CloseRefusal)
                );
            }
            while port.dispatch(&mut store, &id).await.unwrap().is_some() {}
        }
        use crate::services::discord::safety_refusal_card::refused;
        let api = crate::services::discord::admin_host_guard::tests::Recorder::start().await;
        let next = if case == "original" {
            refused(channel, "second#safety_classifier", None);
            "third#safety_classifier"
        } else {
            "next#safety_classifier"
        };
        refused(channel, next, Some(api.http.clone()))
            .unwrap()
            .await
            .unwrap();
        assert!(api.take().iter().any(|call| call.starts_with("POST ")
            && call.contains(&format!("/channels/{channel}/messages"))));
        if observe {
            let state = shared.mailbox(key.channel_id).snapshot().await;
            assert!(Arc::ptr_eq(&actor, state.cancel_token.as_ref().unwrap()));
            assert!(!store.settlement().queue_eligible(&id));
        }
        let mut visible = std::collections::BTreeSet::new();
        for op in shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target == target)
        {
            if op.add {
                assert_ne!(op.emoji, '✅', "{case}: refused input marked complete");
                visible.insert(op.emoji);
            } else {
                visible.remove(&op.emoji);
            }
        }
        assert!(visible.is_empty(), "{case}: stale reactions {visible:?}");
        assert!(matches!(
            store.settlement().attempt(&waiting).unwrap().phase,
            owner::AttemptPhase::Planned { .. }
        ));
        let posted: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(posted, 0);
    }

    const T2_CHANNEL: u64 = 1_430_000_000_008_691_000;

    pub(super) fn queued_t2_clear_children(path: &str, variants: std::ops::Range<u64>) {
        use crate::services::discord::krx_session_host_test_host::hosted_termination_rig as hosted;
        let mut failures = Vec::new();
        for variant in variants {
            let home = tempfile::tempdir().unwrap();
            let output = hosted::child_command(path, T2_CHANNEL + variant, home.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success()
                || !stdout.lines().any(|line| {
                    line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")
                })
            {
                failures.push(format!(
                    "T2 variant={variant}: {}\n{stdout}\n{stderr}",
                    output.status
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    pub(super) fn queued_t2_clear_child() -> bool {
        use crate::services::discord::krx_session_host_test_host::hosted_termination_rig as hosted;
        use crate::services::tui_o::cutover::test_override::CHANNELS_ENV;

        if !hosted::is_child() {
            return false;
        }
        let channels: serde_json::Value =
            serde_json::from_str(&std::env::var(CHANNELS_ENV).unwrap()).unwrap();
        let channel = channels[0][0].as_u64().unwrap();
        assert!((T2_CHANNEL..T2_CHANNEL + 19).contains(&channel));
        let rig = hosted::P11TerminationRig::boot(channel);
        let install = rig.thread_installer();
        install();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .on_thread_start(install)
            .build()
            .unwrap()
            .block_on(async {
                if channel >= T2_CHANNEL + 17 {
                    queued_t2_clear(&rig, channel, false, true).await;
                } else if channel >= T2_CHANNEL + 2 {
                    restarted_unresolved_clear(&rig, channel).await;
                } else {
                    queued_t2_clear(&rig, channel, channel == T2_CHANNEL + 1, false).await;
                }
            });
        true
    }

    async fn restarted_unresolved_clear(
        rig: &crate::services::discord::krx_session_host_test_host::hosted_termination_rig::P11TerminationRig,
        channel: u64,
    ) {
        use super::super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve_at};
        use crate::services::discord::{
            commands::clear_channel_session_state, host_teardown_gate::test_support::channel_key,
            krx_session_host_test_host::hosted_termination_rig as hosted,
        };
        use crate::services::turn_orchestrator::persisted_holds_input;
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

        let fixture =
            CompletionFixture::in_runtime(TestRuntimeRootGuard::with_isolated_config()).await;
        std::fs::create_dir_all(&fixture.root).unwrap();
        let runtime = fixture._runtime.path().canonicalize().unwrap();
        let shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 1);
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let _hosted = readiness.claim_for_test(channel);
        let logical = "AgentDesk-claude-restarted-clear";
        let locator = channel_key(&shared, logical);
        let variant = channel - T2_CHANNEL;
        let executed = matches!(variant, 7 | 8);
        let idle_primary = matches!(variant, 4 | 7..=9);
        let unverified_host = matches!(variant, 10..=12);
        let _switches = if matches!(variant, 10 | 11) {
            rig.bind_legacy(&fixture.pool, &shared.token_hash, &locator)
                .await
        } else {
            rig.bind(
                &fixture.pool,
                &shared.token_hash,
                &locator,
                if idle_primary || matches!(variant, 6 | 12) {
                    hosted::HostedState::Retired
                } else {
                    hosted::HostedState::Bound
                },
            )
            .await
        };
        let pane = rig
            .record(&shared.token_hash, &locator)
            .location
            .unwrap()
            .pane_id;
        sqlx::query(
            "UPDATE sessions SET claude_session_id = 'native', raw_provider_session_id = 'native',
             claude_session_id_recorded_at = NOW() WHERE session_key = $1",
        )
        .bind(&locator)
        .execute(&fixture.pool)
        .await
        .unwrap();
        let make_source = |name: &str| {
            let transcript = fixture.root.join(name);
            std::fs::write(&transcript, "").unwrap();
            let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
                &transcript.metadata().unwrap(),
            );
            crate::domain::human_input::native_source::Source {
                target: json!({
                    "host": "herdr_core", "root": runtime, "owner": logical, "execution_nonce": hosted::EXECUTION,
                }),
                provider: "claude".into(),
                session_id: "native".into(),
                transcript,
                file: [dev, ino],
                offset: 0,
                binding_watermark: None,
            }
        };
        use crate::services::turn_orchestrator::native_settlement::{AttemptPhase, Disposition};
        let committed = matches!(variant, 3 | 6);
        let mut source = make_source("restarted-source.jsonl");
        let mut prior = if matches!(variant, 2 | 5) {
            make_source("previous-source.jsonl")
        } else {
            source.clone()
        };
        if variant == 2 {
            prior.target["owner"] = json!("AgentDesk-claude-before-rename");
        }
        prior.target["execution_nonce"] = json!("previous-execution");
        let recent = (chrono::Utc::now().timestamp_millis() as u64 - 1420070400000) << 22;
        let (old, old_key) = r3_reserve_at(
            &shared,
            channel,
            (recent, "already submitted", None),
            "previous-held",
            &prior,
            false,
            true,
        )
        .await;
        if matches!(variant, 2 | 5) {
            shared
                .restart
                .native_channel_owners
                .get()
                .unwrap()
                .bind_source_for_tests(channel, &old, prior.clone(), 1)
                .await
                .unwrap();
        }
        r3_keyed(&shared, channel, &old, &old_key).await;
        let clear_idle = async |shared: &Arc<SharedData>| {
            let http = Arc::new(poise::serenity_prelude::Http::new(""));
            let report = await_within(
                clear_channel_session_state(
                    &http,
                    shared,
                    &ProviderKind::Claude,
                    ChannelId::new(channel),
                    "/clear",
                ),
                WAIT_CAP,
            )
            .await
            .unwrap();
            assert!(report.confirmed(), "{report:?}");
            assert!(rig.writes().is_empty());
            let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
            assert_eq!(notices, 0);
            assert_ne!(
                persisted_holds_input(&ProviderKind::Claude, &shared.token_hash)
                    .unwrap()
                    .get(&channel),
                Some(&Some(true))
            );
        };
        use crate::services::discord::turn_finalizer::native_effects::port_for_tests;
        use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
        let retry = async |shared: &Arc<SharedData>| {
            let bindings = Arc::new(ChannelBindingLog::new(channel, ShadowProvider::Claude));
            port_for_tests(channel, shared.clone(), bindings)
                .inner
                .retry()
                .await;
        };
        if committed {
            let owner = shared
                .restart
                .native_channel_owners
                .get()
                .unwrap()
                .channel(channel)
                .await
                .unwrap();
            let mut state = owner.lock().await;
            let mut ticket = state.native_ticket(&old).unwrap();
            ticket.source = Some(prior);
            let evidence = serde_json::from_value(json!({
                "namespace": old.namespace, "ticket": ticket, "range":[0,1],
                "disposition":"withdrawn_not_executed"
            }))
            .unwrap();
            let (command, capture) = capture_evidence(
                state.settlement().attempt(&old).unwrap(),
                &old,
                &evidence,
                None,
                None,
                false,
            )
            .unwrap();
            state
                .publish_effect(old.clone(), command, capture)
                .await
                .unwrap();
            drop(state);
            if channel == T2_CHANNEL + 6 {
                retry(&shared).await;
                let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
                    .fetch_one(&fixture.pool)
                    .await
                    .unwrap();
                assert_eq!(notices, 0);
                assert!(matches!(
                    owner.lock().await.settlement().attempt(&old).unwrap().phase,
                    AttemptPhase::Retired {
                        disposition: Disposition::Withdrawn,
                        ..
                    }
                ));
                use crate::domain::host_observation::EffortResume;
                use crate::services::discord::runtime_store::channel_prefs::{
                    TerminalMove, begin_terminal_move, terminal_moves,
                };
                use crate::services::session_host::{HostKind, thread_host};
                let mut note = TerminalMove {
                    host: HostKind::HerdrCore.as_str().into(),
                    resume: Some(EffortResume {
                        original: None,
                        operation: "terminal-switch".into(),
                        native_session: "native".into(),
                        retired_nonce: hosted::EXECUTION.into(),
                        required: true,
                    }),
                };
                begin_terminal_move(&fixture.pool, channel, &note)
                    .await
                    .unwrap();
                thread_host::begin_switch(channel, HostKind::HerdrCore, note.resume.take());
                clear_idle(&shared).await;
                assert_eq!(
                    terminal_moves(&fixture.pool).await.unwrap(),
                    [(channel, note)]
                );
                thread_host::end_switch(channel, false);
                return;
            }
        }
        let delete_session = async || {
            let deleted = sqlx::query("DELETE FROM sessions WHERE session_key = $1")
                .bind(&locator)
                .execute(&fixture.pool)
                .await
                .unwrap();
            assert_eq!(deleted.rows_affected(), 1);
        };
        if variant == 5 {
            delete_session().await;
        }
        if matches!(variant, 2 | 5) {
            retry(&shared).await;
            let owner = super::super::native_redesign_red::r3_channel(&shared, channel).await;
            let state = owner.lock().await;
            let phase = &state.settlement().attempt(&old).unwrap().phase;
            assert!(
                matches!(
                    phase,
                    AttemptPhase::Retired {
                        disposition: Disposition::Cancelled,
                        ..
                    }
                ),
                "variant {variant} after retry: {phase:?}"
            );
            assert!(!state.settlement().queue_eligible(&old));
            assert!(rig.writes().is_empty());
        }
        if variant == 5 {
            clear_idle(&shared).await;
            return;
        }
        if executed || variant == 9 {
            source.target["execution_nonce"] = json!("older-primary");
            if variant == 8 {
                source.target["host"] = json!("tmux");
            }
        }
        if unverified_host {
            source.target["host"] = json!("tmux");
            source.target["execution_nonce"] = json!("unverified-execution");
        }
        let message = recent + 1;
        let text = "한국어 원본 입력";
        let mut input = b2b_context(channel, message);
        input.tmux_session_name = Some(logical.into());
        input.session_key = Some(locator.clone());
        let (attempt, reservation) = r3_reserve_at(
            &shared,
            channel,
            (message, text, (variant != 9).then(|| input.stored())),
            "restarted-clear",
            &source,
            true,
            true,
        )
        .await;
        let owners = shared.restart.native_channel_owners.get().unwrap();
        owners
            .bind_source_for_tests(channel, &attempt, source, 1)
            .await
            .unwrap();
        r3_keyed(&shared, channel, &attempt, &reservation).await;
        if unverified_host {
            use crate::services::tui_input::human_frame::history::v2::Registry;
            if variant == 11 {
                drop(shared);
                let restarted = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);
                let owner = restarted
                    .restart
                    .native_channel_owners
                    .get()
                    .unwrap()
                    .channel(channel)
                    .await
                    .unwrap();
                retry(&restarted).await;
                let state = owner.lock().await;
                assert!(matches!(
                    state.settlement().attempt(&attempt).unwrap().phase,
                    AttemptPhase::Keyed { .. }
                ));
                assert!(!state.settlement().queue_eligible(&attempt));
                return;
            }
            let owner = owners.channel(channel).await.unwrap();
            let entry = Fixture {
                ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
                history: Registry::at(fixture.root.join("frames.json")),
                input: serde_json::Value::Null,
            };
            let (key, actor) = b2b_active(&entry, &shared).await;
            assert_eq!(key.generation, shared.restart.current_generation);
            retry(&shared).await;
            let current = shared.mailbox(key.channel_id).try_snapshot().await.unwrap();
            assert!(
                current
                    .cancel_token
                    .as_ref()
                    .is_some_and(|token| Arc::ptr_eq(token, &actor))
            );
            let state = owner.lock().await;
            assert!(matches!(
                state.settlement().attempt(&attempt).unwrap().phase,
                AttemptPhase::Keyed { .. }
            ));
            assert!(matches!(
                state.settlement().attempt(&old).unwrap().phase,
                AttemptPhase::Retired { .. }
            ));
            drop(state);
            if variant == 10 {
                delete_session().await;
                retry(&shared).await;
                assert!(matches!(
                    owner
                        .lock()
                        .await
                        .settlement()
                        .attempt(&attempt)
                        .unwrap()
                        .phase,
                    AttemptPhase::Keyed { .. }
                ));
            }
            return;
        }
        if variant >= 13 {
            use crate::services::discord::commands::ClearCommand;
            use crate::services::tui_input::human_frame::history::v2::Registry;
            use crate::services::turn_orchestrator::native_settlement::{ClearAck, ClearEvent};
            let owner = owners.channel(channel).await.unwrap();
            let entry = Fixture {
                ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
                history: Registry::at(fixture.root.join("frames.json")),
                input: serde_json::Value::Null,
            };
            let (key, actor) = b2b_active(&entry, &shared).await;
            let mailbox = shared.mailbox(key.channel_id);
            let http = Arc::new(poise::serenity_prelude::Http::new(""));
            let clear = async |command: ClearCommand| {
                command
                    .run(&http, &shared, &ProviderKind::Claude, key.channel_id, "7")
                    .await
                    .unwrap()
            };
            let marker = crate::services::session_host::session_temp_path(logical, "host_kind");
            let hidden = fixture.root.join("hidden-marker");
            std::fs::rename(&marker, &hidden).unwrap();
            let failed = clear(ClearCommand::Slash).await;
            std::fs::rename(&hidden, &marker).unwrap();
            assert!(!failed.confirmed());
            assert!(rig.writes().is_empty());
            assert!(
                owner
                    .lock()
                    .await
                    .settlement()
                    .clear_fence()
                    .unwrap()
                    .selector_result()
                    .is_some()
            );
            let current = mailbox.snapshot().await;
            assert!(current.holds_input());
            assert!(Arc::ptr_eq(current.cancel_token.as_ref().unwrap(), &actor));
            if variant != 13 {
                adk_discord::services::discord::turn_finalizer::active_supply::cancel_captured(
                    &owner, &attempt,
                )
                .await
                .unwrap();
                let mut state = owner.lock().await;
                let permit = state.settlement().clear_permit().unwrap();
                state
                    .commit_clear(ClearEvent::Ack(permit, ClearAck::Cancelled))
                    .await
                    .unwrap();
                assert!(!state.settlement().effect_ready(&attempt));
                drop(state);
                match variant {
                    14 => {
                        let report = clear(ClearCommand::Slash).await;
                        assert!(report.confirmed(), "{report:?}");
                    }
                    _ => {
                        use crate::services::discord::health::HealthRegistry;
                        let registry = Arc::new(HealthRegistry::new());
                        crate::services::discord::host_teardown_gate::test_support::allow_channels(
                            &shared,
                            &[channel],
                        )
                        .await;
                        registry.register("claude".into(), shared.clone()).await;
                        sqlx::query("UPDATE sessions SET status = 'turn_active', last_heartbeat = NOW() WHERE session_key = $1")
                            .bind(&locator).execute(&fixture.pool).await.unwrap();
                        let mut config = crate::config::Config::default();
                        config.server.auth_token = Some("clear-retry".into());
                        let app = crate::server::routes::cancel_route_test_app(
                            config,
                            Some(fixture.pool.clone()),
                            Some(registry),
                            hosted::NODE,
                        );
                        let (_, _rest) =
                            crate::services::discord::shared_state::test_rest::recording_mock(
                                7000, channel,
                            )
                            .await;
                        let (uri, payload) = if variant == 15 {
                            (
                                format!("/channels/{channel}/clear"),
                                json!({"reason":"retry","provider":"claude"}),
                            )
                        } else {
                            (format!("/turns/{channel}/cancel?force=true"), json!({}))
                        };
                        let (status, body) = crate::server::routes::cancel_route_test_post(
                            &app,
                            &uri,
                            &[
                                ("authorization", "Bearer clear-retry"),
                                ("content-type", "application/json"),
                            ],
                            &payload.to_string(),
                        )
                        .await;
                        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
                        if variant == 15 {
                            assert_eq!(body["cleared"], true, "{body}");
                        } else {
                            assert_eq!(body["termination"]["result"], "retired", "{body}");
                        }
                    }
                }
                assert_eq!(rig.writes().len(), 1);
                assert!(
                    owner
                        .lock()
                        .await
                        .settlement()
                        .clear_fence()
                        .unwrap()
                        .confirmed()
                );
                let state = mailbox.snapshot().await;
                assert!(state.cancel_token.is_none() && !state.holds_input());
                return;
            }
        }
        if executed || variant == 13 {
            use crate::db::session_transcripts::capture_native_transcript_revision;
            use crate::services::tui_input::human_frame::history::v2::Registry;
            use crate::services::turn_orchestrator::native_settlement as settlement;
            use sha2::{Digest, Sha256};
            let owner = owners.channel(channel).await.unwrap();
            let mut store = owner.lock().await;
            let entry = Fixture {
                ticket: store.native_ticket(&attempt).unwrap(),
                history: Registry::at(fixture.root.join("frames.json")),
                input: serde_json::Value::Null,
            };
            let proof = proof_in(
                &entry,
                &attempt.namespace,
                Some("already answered"),
                super::Disposition::Executed,
            );
            let (row, end) = proof.membership_range.unwrap();
            let source = entry.ticket.source.as_ref().unwrap();
            let receipt = settlement::Receipt {
                source: settlement::SourceId {
                    path: source.transcript.display().to_string(),
                    ino: source.file[1],
                },
                generation: shared.restart.current_generation,
                kind: settlement::ReceiptKind::User,
                row,
                end,
            };
            assert!(
                store
                    .record_exact_receipt(
                        &attempt,
                        &entry.ticket,
                        receipt,
                        "own",
                        &hex::encode(Sha256::digest(text.as_bytes())),
                        proof.range.1
                    )
                    .await
                    .unwrap()
            );
            let version = capture_native_transcript_revision(
                &fixture.pool,
                &turn(&input),
                &channel.to_string(),
            )
            .await
            .unwrap();
            let (command, capture) = capture_evidence(
                store.settlement().attempt(&attempt).unwrap(),
                &attempt,
                &proof,
                None,
                Some(version),
                false,
            )
            .unwrap();
            store
                .publish_effect(attempt.clone(), command, capture)
                .await
                .unwrap();
            drop(store);
            if variant == 13 {
                assert!(
                    NativeEffectPorts::new(&shared)
                        .drive(&owner, &attempt)
                        .await
                        .unwrap()
                );
                let state = shared.mailbox(ChannelId::new(channel)).snapshot().await;
                assert!(state.cancel_token.is_none() && !state.holds_input());
                let outcome: String =
                    sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id=$1")
                        .bind(turn(&input))
                        .fetch_one(&fixture.pool)
                        .await
                        .unwrap();
                assert_eq!(outcome, "completed");
                return;
            }
            drop(owner);
            drop(shared);
            let restarted = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);
            clear_idle(&restarted).await;
            let owner = restarted
                .restart
                .native_channel_owners
                .get()
                .unwrap()
                .channel(channel)
                .await
                .unwrap();
            let state = owner.lock().await;
            assert!(matches!(
                state.settlement().attempt(&attempt).unwrap().phase,
                AttemptPhase::Retired {
                    disposition: Disposition::Executed,
                    ..
                }
            ));
            assert!(!state.settlement().queue_eligible(&attempt));
            return;
        }
        if idle_primary {
            clear_idle(&shared).await;
            return;
        }
        let refused: crate::services::turn_orchestrator::PendingQueueItem =
            serde_json::from_value(json!({
                "author_id": 7, "message_id": message + 1, "channel_id": channel,
                "text": "refused input", "queued_generation": 1,
            }))
            .unwrap();
        shared
            .mailbox(ChannelId::new(channel))
            .v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                assert!(owner.enqueue(&refused).map_err(String::from)?);
                let front = owner.front().ok_or("refused front missing")?;
                owner.grant_front(&front)?;
                owner
                    .claim_turn(front.1.message_id, &front)
                    .ok_or("refused claim missing")?;
                let number = owner.claim_number();
                owner
                    .start_failed(
                        &front,
                        number,
                        std::slice::from_ref(&front.1),
                        crate::services::turn_orchestrator::queued_head::v2_types::StartFailureKind::ProviderUnsupported,
                        "fixture refusal",
                    )?
                    .map(drop)
                    .ok_or_else(|| "refusal not committed".to_owned())
            })
            .await
            .unwrap();
        let token = shared.token_hash.clone();
        let held = || persisted_holds_input(&ProviderKind::Claude, &token).unwrap();
        assert_eq!(held().get(&channel), Some(&Some(true)));
        let turn_id = crate::db::turns::discord_turn_id(channel, message);
        drop(shared);
        let shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);

        let stamp = runtime.join(format!(
            "runtime/native-settlement/claude~{token}/{channel}.active"
        ));
        assert!(stamp.is_file());
        if channel == T2_CHANNEL + 2 {
            let recovery = shared.clone();
            crate::services::discord::session_termination::probe_after_capture(Box::new(
                move || {
                    Box::pin(async move {
                        let ports =
                            crate::services::discord::commands::control::native::clear_ports();
                        (ports.resume)(&recovery, ChannelId::new(channel)).await;
                    })
                },
            ));
        }
        let _trace = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::ERROR)
                .with_ansi(false)
                .with_test_writer()
                .finish(),
        );
        let http = Arc::new(poise::serenity_prelude::Http::new(""));
        let report = await_within(
            clear_channel_session_state(
                &http,
                &shared,
                &ProviderKind::Claude,
                ChannelId::new(channel),
                "/clear",
            ),
            WAIT_CAP,
        )
        .await
        .unwrap();
        assert!(report.confirmed(), "{report:?}");
        assert_eq!(
            rig.writes(),
            [(hosted::SINGLE_PANE_TERMINATION.to_owned(), pane)]
        );
        let owner = shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .existing(channel)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !owner
                .lock()
                .await
                .settlement()
                .attempt(&attempt)
                .unwrap()
                .phase
                .unresolved()
        );
        {
            let store = owner.lock().await;
            let phase = &store.settlement().attempt(&old).unwrap().phase;
            assert!(
                matches!(phase, AttemptPhase::Retired { disposition, .. }
                if !committed || *disposition == Disposition::Withdrawn),
                "{phase:?}"
            );
            assert!(!store.settlement().queue_eligible(&old));
        }
        let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(notices, 0);
        let outcome: String =
            sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id=$1")
                .bind(&turn_id)
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        assert_eq!(outcome, "cancelled");
        assert!(stamp.is_file());
        assert!(matches!(held().get(&channel), None | Some(Some(false))));
    }

    async fn queued_t2_clear(
        rig: &crate::services::discord::krx_session_host_test_host::hosted_termination_rig::P11TerminationRig,
        channel: u64,
        executed: bool,
        joined_case: bool,
    ) {
        use super::super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve_at};
        use crate::db::session_transcripts::capture_native_transcript_revision;
        use crate::domain::human_input::native_source::Source;
        use crate::services::discord::{
            commands::clear_channel_session_state,
            host_teardown_gate::test_support::channel_key,
            krx_session_host_test_host::hosted_termination_rig as hosted,
            queue_dispatch::persistence_context,
            turn_finalizer::{
                cleanup::{begin_reaction_cleanup_recording, take_reaction_cleanup_records},
                native_effects::{NativeEffectPorts, capture_evidence},
            },
        };
        use crate::services::tui_input::human_frame::history::v2::Registry;
        use crate::services::turn_orchestrator::{PendingQueueItem, native_settlement as owner};
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
        use sha2::{Digest, Sha256};

        let fixture =
            CompletionFixture::in_runtime(TestRuntimeRootGuard::with_isolated_config()).await;
        std::fs::create_dir_all(&fixture.root).unwrap();
        let runtime = fixture._runtime.path().canonicalize().unwrap();
        let shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 1);
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(poise::serenity_prelude::Http::new("")));
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let _hosted = readiness.claim_for_test(channel);
        let channel_id = ChannelId::new(channel);
        let logical = "AgentDesk-claude-t2-clear";
        let locator = channel_key(&shared, logical);
        let selected = "native";
        let record = rig.record(&shared.token_hash, &locator);
        let launch = hosted::claude_launch(&record, selected);
        let _switches = rig
            .bind_as(
                &fixture.pool,
                (&shared.token_hash, &locator),
                hosted::HostedState::Bound,
                "claude",
                &launch.path,
            )
            .await;
        let pane = record.location.clone().unwrap().pane_id;
        let exact_close = [(hosted::SINGLE_PANE_TERMINATION.to_owned(), pane)];
        sqlx::query(
            "UPDATE sessions SET claude_session_id = $2, raw_provider_session_id = $2,
             claude_session_id_recorded_at = NOW() WHERE session_key = $1",
        )
        .bind(&locator)
        .bind(selected)
        .execute(&fixture.pool)
        .await
        .unwrap();

        let transcript_path = fixture.root.join("t2-source.jsonl");
        std::fs::write(&transcript_path, "").unwrap();
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
            &transcript_path.metadata().unwrap(),
        );
        let source = Source {
            target: json!({
                "host": "herdr_core", "root": runtime, "owner": logical, "execution_nonce": hosted::EXECUTION,
            }),
            provider: "claude".into(),
            session_id: selected.into(),
            transcript: transcript_path,
            file: [dev, ino],
            offset: 0,
            binding_watermark: None,
        };
        let mut turn_context = b2b_context(channel, channel + 1);
        turn_context.tmux_session_name = Some(logical.into());
        turn_context.session_key = Some(locator.clone());
        let turn_id = turn(&turn_context);
        let (attempt, reservation) = r3_reserve_at(
            &shared,
            channel,
            (
                turn_context.user_msg_id,
                &turn_context.user_text,
                Some(turn_context.stored()),
            ),
            "t2-clear",
            &source,
            true,
            true,
        )
        .await;
        let owners = shared.restart.native_channel_owners.get().unwrap();
        owners
            .bind_source_for_tests(channel, &attempt, source.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, channel, &attempt, &reservation).await;
        let owner = owners.channel(channel).await.unwrap();
        let input = Fixture {
            ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
            history: Registry::at(fixture.root.join("frames.json")),
            input: serde_json::Value::Null,
        };
        let (key, _) = b2b_active(&input, &shared).await;

        let joined = key.user_msg_id + 1;
        let waiting = key.user_msg_id + if joined_case { 2 } else { 1 };
        let mailbox = shared.mailbox(channel_id);
        if joined_case {
            use std::io::Write;
            let opening = json!({"type":"user", "uuid":"own", "sessionId":"native", "message":{"content":turn_context.user_text}});
            std::fs::write(&source.transcript, format!("{opening}\n")).unwrap();
            let mut joined_source = source.clone();
            joined_source.offset = std::fs::metadata(&source.transcript).unwrap().len();
            let body = "joined paste";
            let (peer, peer_key) = r3_reserve_at(
                &shared,
                channel,
                (joined, body, None),
                "t2-clear-joined",
                &joined_source,
                false,
                true,
            )
            .await;
            owners
                .bind_source_for_tests(channel, &peer, joined_source, 1)
                .await
                .unwrap();
            r3_keyed(&shared, channel, &peer, &peer_key).await;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&source.transcript)
                .unwrap();
            for row in [
                json!({"type":"queue-operation", "operation":"enqueue", "sessionId":"native", "content":body}),
                json!({"type":"queue-operation", "operation":"remove", "sessionId":"native", "content":body, "reason":"absorbed_mid_turn"}),
                json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{"type":"queued_command", "prompt":body, "commandMode":"prompt", "origin":{"kind":"human"}}}),
                json!({"type":"assistant", "uuid":"own-answer", "sessionId":"native", "apiBlockIndex":0, "message":{"id":"own-answer", "role":"assistant", "stop_reason":"end_turn", "content":[{"type":"text", "text":"the absorbed answer"}]}}),
            ] {
                writeln!(file, "{row}").unwrap();
            }
            drop(file);
            let mut capture =
                SupplyCapture::new(&input, &fixture.root.join("clear-joined-writer"), true);
            capture.poll(&shared).await;
            assert!(matches!(
                owner
                    .lock()
                    .await
                    .settlement()
                    .attempt(&peer)
                    .unwrap()
                    .phase,
                owner::AttemptPhase::Receipted { .. }
            ));
            assert!(
                shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .any(|op| op.target.message_id.get() == joined && op.emoji == '➕' && op.add)
            );
        }
        let item: PendingQueueItem = serde_json::from_value(json!({
            "author_id": 7, "message_id": waiting, "channel_id": channel,
            "text": "waiting original", "queued_generation": 1,
        }))
        .unwrap();
        assert!(
            mailbox
                .v2_request(move |slot| slot.as_mut().unwrap().enqueue(&item).map_err(String::from))
                .await
                .unwrap()
        );
        queued_view(&shared, channel, waiting, key.generation).await;
        let queued = |shared: Arc<SharedData>| async move {
            let persistence = persistence_context(&shared, &ProviderKind::Claude, channel_id);
            let mailbox = shared.mailbox(channel_id);
            mailbox
                .v2_ensure_channel(&persistence, channel_id)
                .await
                .unwrap();
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .unwrap()
                        .capture_native_clear(&persistence, channel_id, |_| false)
                        .map(|(queue, _)| queue.originals())
                })
                .await
                .unwrap()
        };
        let originals = std::collections::BTreeSet::from([waiting]);
        assert_eq!(queued(shared.clone()).await, originals);

        let evidence = (!joined_case).then(|| {
            proof_in(
                &input,
                &attempt.namespace,
                Some("queued T2"),
                Disposition::Executed,
            )
        });
        let receipt = evidence.as_ref().map(|evidence| {
            let (start, end) = evidence.membership_range.unwrap();
            owner::Receipt {
                source: owner::SourceId {
                    path: source.transcript.display().to_string(),
                    ino,
                },
                generation: key.generation,
                kind: owner::ReceiptKind::User,
                row: start,
                end,
            }
        });
        let frame = hex::encode(Sha256::digest(turn_context.user_text.as_bytes()));
        if executed {
            let evidence = evidence.as_ref().unwrap();
            let version =
                capture_native_transcript_revision(&fixture.pool, &turn_id, &channel.to_string())
                    .await
                    .unwrap();
            let mut store = owner.lock().await;
            assert!(
                store
                    .record_exact_receipt(
                        &attempt,
                        &input.ticket,
                        receipt.clone().unwrap(),
                        "own",
                        &frame,
                        evidence.range.1
                    )
                    .await
                    .unwrap()
            );
            let (command, capture) = capture_evidence(
                store.settlement().attempt(&attempt).unwrap(),
                &attempt,
                evidence,
                None,
                Some(version),
                true,
            )
            .unwrap();
            store
                .publish_effect(attempt.clone(), command, capture)
                .await
                .unwrap();
        }
        let mut latch = if executed {
            let mut tx = fixture.pool.begin().await.unwrap();
            sqlx::query(
            "INSERT INTO turns (turn_id, channel_id, started_at, finished_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(&turn_id)
        .bind(channel.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
            Some(tx)
        } else {
            None
        };
        let _host = joined_case.then(|| {
            let host = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "AGENTDESK_INSTANCE_ID",
                std::ffi::OsStr::new(&record.owner.owner_node),
            );
            hosted::bind_claude_source(&record, selected, &source.transcript);
            host
        });
        let unread_end = channel == T2_CHANNEL + 18;
        if unread_end {
            use std::io::Write;
            let end = json!({"type":"system", "subtype":"turn_duration", "sessionId":"native"});
            let file = std::fs::OpenOptions::new()
                .append(true)
                .open(&source.transcript);
            writeln!(file.unwrap(), "{end}").unwrap();
        }
        let end_check = (!executed).then(|| rig.pause_end_check());
        begin_reaction_cleanup_recording();
        let clear = tokio::spawn({
            let shared = shared.clone();
            async move {
                let http = Arc::new(poise::serenity_prelude::Http::new(""));
                clear_channel_session_state(
                    &http,
                    &shared,
                    &ProviderKind::Claude,
                    channel_id,
                    "/clear",
                )
                .await
                .unwrap()
            }
        });
        if let Some(latch) = latch.take() {
            poll_within(
                async || {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS (
                       SELECT 1 FROM pg_stat_activity WHERE datname = current_database()
                       AND wait_event_type = 'Lock' AND query LIKE 'INSERT INTO turns%')",
                    )
                    .fetch_one(&fixture.pool)
                    .await
                    .map_err(|e| e.to_string())?;
                    waiting
                        .then_some(())
                        .ok_or_else(|| "clear not waiting on prior receipt".into())
                },
                WAIT_CAP,
                "T2 execution receipt",
            )
            .await
            .unwrap();
            let store = owner.lock().await;
            assert!(
                store
                    .settlement()
                    .clear_fence()
                    .unwrap()
                    .discarded()
                    .is_none()
            );
            assert!(!store.settlement().clear_removal_ready());
            drop(store);
            assert!(rig.writes().is_empty());
            assert_eq!(queued(shared.clone()).await, originals);
            let ids = crate::db::dispatched_sessions::load_provider_session_ids_pg(
                &fixture.pool,
                &locator,
                Some("claude"),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(ids.claude_session_id.as_deref(), Some(selected));
            assert!(transcript(&fixture.pool, &turn_id).await.is_none());
            assert_eq!(
                sqlx::query("UPDATE sessions SET last_heartbeat = NOW() WHERE session_key = $1")
                    .bind(&locator)
                    .execute(&fixture.pool)
                    .await
                    .unwrap()
                    .rows_affected(),
                1,
            );
            latch.rollback().await.unwrap();
        }
        if let Some(hosted::EndCheckPause { arrived, release }) = end_check {
            await_within(arrived, WAIT_CAP).await.unwrap();
            let state = owner.lock().await;
            let progress = state.settlement().clear_fence().unwrap();
            assert!(!progress.cancelled());
            assert!(!progress.confirmed());
            assert!(take_reaction_cleanup_records().is_empty());
            begin_reaction_cleanup_recording();
            drop(state);
            release.send(()).unwrap();
        }
        let report = await_within(clear, WAIT_CAP).await.unwrap();
        assert!(report.confirmed(), "{report:?}");
        let answered = executed || unread_end;
        poll_within(
            async || {
                let ops = shared.turn_view_reconciler.ops();
                let shown = ['✅', '🛑'].map(|mark| {
                    ops.iter().any(|op| {
                        op.target.message_id.get() == key.user_msg_id && op.emoji == mark && op.add
                    })
                });
                (shown == [answered, !answered])
                    .then_some(())
                    .ok_or_else(|| format!("answered={answered} marks={shown:?}"))
            },
            WAIT_CAP,
            "a cleared input shows how its answer ended",
        )
        .await
        .unwrap();
        if unread_end {
            return fixture.close().await;
        }
        assert!(report.stopped_turn(), "{report:?}");
        if joined_case {
            let ends = crate::services::tui_o::store::clear_end::read(&runtime, channel).unwrap();
            assert_eq!(
                ends.len(),
                1,
                "a cleared session must not look like direct input"
            );
            assert_eq!(ends[0].basis, "confirmed_clear");
            assert_eq!(ends[0].execution_nonce, hosted::EXECUTION);
            assert_eq!(ends[0].source.path, source.transcript);
        }
        if !executed && !joined_case {
            assert!(
                owner
                    .lock()
                    .await
                    .record_exact_receipt(
                        &attempt,
                        &input.ticket,
                        receipt.unwrap(),
                        "own",
                        &frame,
                        evidence.as_ref().unwrap().range.1
                    )
                    .await
                    .is_err()
            );
        }
        let mut reactions: Vec<_> = take_reaction_cleanup_records()
            .iter()
            .map(|record| record.message_id)
            .collect();
        reactions.sort_unstable();
        let mut cleared = vec![waiting];
        if !executed {
            cleared.push(key.user_msg_id);
        }
        if joined_case {
            cleared.push(joined);
        }
        cleared.sort_unstable();
        assert_eq!(reactions, cleared);
        assert_eq!(report.discarded_count(), Some(1));
        assert_eq!(rig.writes(), exact_close);
        assert_eq!(
            hosted::row(&fixture.pool, &locator).await,
            Some((hosted::HostedState::Retired, hosted::EXECUTION.into())),
        );
        assert!(!hosted::held());
        assert!(mailbox.snapshot().await.cancel_token.is_none());
        assert!(queued(shared.clone()).await.is_empty());
        assert!(
            !mailbox
                .v2_request(|slot| Ok(slot.as_ref().unwrap().has_native_held()))
                .await
                .unwrap()
        );

        let (permit, exact, request) = {
            let mut store = owner.lock().await;
            let state = store.settlement();
            let progress = state.clear_fence().unwrap();
            assert_eq!(progress.discarded(), Some(&originals));
            assert_eq!(
                progress.selector_result(),
                Some(owner::SelectorResult::Reset)
            );
            assert_eq!(progress.cancelled(), !executed);
            assert!(!state.queue_eligible(&attempt));
            assert_eq!(state.pending_effects().count(), 0);
            let permit = state.clear_permit().unwrap();
            let exact = progress.host_result().unwrap().clone();
            assert!(matches!(&exact, owner::ClearHostResult::ExactEnd(end)
            if end.locator == locator && end.execution.execution_nonce == hosted::EXECUTION));
            let request = progress.fence().request;
            let owner::ClearHostResult::ExactEnd(mut other) = exact.clone() else {
                unreachable!();
            };
            other.execution.execution_nonce = "successor".into();
            assert!(
                store
                    .commit_clear(owner::ClearEvent::Ack(
                        permit,
                        owner::ClearAck::Host(owner::ClearHostResult::ExactEnd(other)),
                    ))
                    .await
                    .is_err()
            );
            (permit, exact, request)
        };
        let selector: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT claude_session_id, raw_provider_session_id, provider_resume_fence->>'token'
         FROM sessions WHERE session_key = $1",
        )
        .bind(&locator)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(selector, (None, None, Some(request.to_string())));

        let result = || async {
            let receipt: (String, String) =
                sqlx::query_as("SELECT terminal_outcome, xmin::text FROM turns WHERE turn_id = $1")
                    .bind(&turn_id)
                    .fetch_one(&fixture.pool)
                    .await
                    .unwrap();
            let transcript: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT id, xmin::text, assistant_message FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(&turn_id)
        .fetch_all(&fixture.pool)
        .await
        .unwrap();
            (receipt, transcript)
        };
        let before = result().await;
        assert_eq!(before.0.0, if executed { "completed" } else { "cancelled" });
        assert_eq!(before.1.len(), usize::from(executed));
        if executed {
            assert!(before.1[0].2.contains("queued T2"));
        }

        drop(mailbox);
        drop(owner);
        drop(shared);
        let reboot = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);
        let owner = reboot
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .existing(channel)
            .await
            .unwrap()
            .unwrap();
        {
            let mut state = owner.lock().await;
            assert!(state.settlement().clear_fence().unwrap().confirmed());
            assert_ne!(state.settlement().clear_permit(), Some(permit));
            assert!(
                state
                    .commit_clear(owner::ClearEvent::Ack(permit, owner::ClearAck::Host(exact)))
                    .await
                    .is_err()
            );
        }
        assert!(
            NativeEffectPorts::new(&reboot)
                .drive(&owner, &attempt)
                .await
                .unwrap()
        );
        assert!(queued(reboot.clone()).await.is_empty());
        assert_eq!(result().await, before);
        assert_eq!(rig.writes(), exact_close);
        fixture.close().await;
    }
}

struct CompletionFixture {
    _runtime: TestRuntimeRootGuard,
    db: TestPostgresDb,
    pool: PgPool,
    root: PathBuf,
    singleton: crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
}

impl CompletionFixture {
    async fn new() -> Self {
        let runtime = TestRuntimeRootGuard::new();
        Self::in_runtime(runtime).await
    }

    async fn in_runtime(runtime: TestRuntimeRootGuard) -> Self {
        let root = runtime.path().canonicalize().unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let root = root.join("runtime");
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        Self {
            _runtime: runtime,
            db,
            pool,
            root,
            singleton,
        }
    }

    fn shared(&self, generation: u64) -> Arc<SharedData> {
        super::native_redesign_red::r3_boot(
            self.root.parent().unwrap(),
            &self.singleton,
            &self.pool,
            generation,
        )
    }

    async fn primary(
        &self,
        shared: &Arc<SharedData>,
        channel: u64,
        fill: impl FnOnce(&mut ExecutionContext),
    ) -> (
        Fixture,
        crate::services::turn_orchestrator::native_settlement::AttemptId,
        super::terminal::EffectOwner,
        ExecutionContext,
    ) {
        let target = json!({"host":"herdr_core","owner":"fixture-pane","root":self.root,"execution_nonce":"incarnation-1"});
        let mut run = b2b_context(channel, channel + 1);
        fill(&mut run);
        let (fixture, id, owner) = super::terminal::effect_fixture_with_context(
            shared,
            &self.root.join(format!("completion-{channel}.json")),
            channel,
            run.user_msg_id,
            true,
            target,
            Some(run.stored()),
        )
        .await;
        b2b_active(&fixture, shared).await;
        (fixture, id, owner, run)
    }

    async fn commit(
        &self,
        owner: &super::terminal::EffectOwner,
        id: &crate::services::turn_orchestrator::native_settlement::AttemptId,
        input: &Fixture,
        body: Option<&str>,
    ) {
        super::terminal::commit_fixture_effect(
            &self.pool,
            owner,
            id,
            input,
            body,
            Disposition::Executed,
        )
        .await;
    }

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

pub(super) fn proof_in(
    f: &Fixture,
    namespace: &str,
    body: Option<&str>,
    disposition: Disposition,
) -> Evidence {
    let assistant = |id: &str, text: &str| {
        format!(
            "{}\n",
            json!({"type":"assistant","uuid":id,"sessionId":"native",
            "message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}]}})
        )
    };
    let opening = format!(
        "{}\n",
        json!({"type":"user","uuid":"own","sessionId":"native",
        "message":{"content":"한국어 원본 입력"}})
    );
    let opening_end = opening.len() as u64;
    let earlier = body.map_or(String::new(), |_| assistant("earlier", "earlier answer"));
    let start = opening_end + earlier.len() as u64;
    let mut text = opening + &earlier;
    if let Some(body) = body {
        text += &assistant("answer", body);
        text += &format!(
            "{}\n",
            json!({"type":"user","uuid":"follower","sessionId":"native",
            "message":{"content":"follower prompt"}})
        );
        text += &assistant("continuation", "continued answer");
    }
    let closer_start = text.len() as u64;
    text += &format!(
        "{}\n",
        json!({"type":"system","subtype":"turn_duration","sessionId":"native"})
    );
    let end = text.len() as u64;
    std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, text).unwrap();
    Evidence::completed_for_test(
        namespace.into(),
        f.ticket.clone(),
        start,
        (opening_end, closer_start, end),
        "own".into(),
        disposition,
    )
}

fn turn(run: &ExecutionContext) -> String {
    format!("discord:{}:{}", run.channel_id, run.user_msg_id)
}

async fn transcript(pool: &PgPool, turn_id: &str) -> Option<(String, bool)> {
    sqlx::query_as(
        "SELECT assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
    )
    .bind(turn_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

fn append(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let row = json!({"type":"assistant","uuid":"later","sessionId":"native",
        "message":{"id":"later","role":"assistant","content":[{"type":"text","text":text}]}});
    writeln!(
        std::fs::OpenOptions::new().append(true).open(path)?,
        "{row}"
    )
}

#[tokio::test]
async fn a_closed_run_keeps_its_transcript_when_only_later_rows_arrive_during_its_read_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    for (index, (case, kept)) in [
        ("unchanged", true),
        ("grown", true),
        ("shortened", false),
        ("rewritten", false),
        ("replaced", false),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 98790600 + index as u64;
        let key = format!("fixture-host:{case}");
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
            .bind(&key).bind(&shared.token_hash).bind(channel.to_string())
            .execute(&fixture.pool).await.unwrap();
        let (f, id, owner, run) = fixture
            .primary(&shared, channel, |run| run.session_key = Some(key))
            .await;
        let path = f.ticket.source.as_ref().unwrap().transcript.clone();
        let fired = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = fired.clone();
        let _during = after_next_read(move |_| {
            seen.set(true);
            let text = std::fs::read_to_string(&path)?;
            match case {
                "unchanged" => Ok(()),
                "grown" => append(&path, "next run"),
                "shortened" => std::fs::write(&path, &text[..1]),
                "rewritten" => std::fs::write(&path, text.replace("own answer", "new answer")),
                _ => {
                    let next = path.with_extension("next");
                    std::fs::write(&next, text)?;
                    std::fs::rename(&next, &path)
                }
            }
        });
        fixture.commit(&owner, &id, &f, Some("own answer")).await;
        assert!(fired.get(), "{case}");
        assert!(
            NativeEffectPorts::new(&shared)
                .drive(&owner, &id)
                .await
                .unwrap()
        );
        let stored: Option<(Option<String>, String)> = sqlx::query_as(
            "SELECT session_key, assistant_message FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(turn(&run))
        .fetch_optional(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(stored.is_some(), kept, "{case}: {stored:?}");
        if let Some((session, body)) = stored {
            assert_eq!(session, run.session_key);
            assert!(body.contains("own answer") && body.contains("continued answer"));
            assert!(!body.contains("next run"), "{body}");
        }
    }
    fixture.close().await;
}

#[test]
fn native_8148_completion_records_only_its_own_run_once_pg() {
    if work_dispatch::queued_t2_clear_child() {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(completion_records_only_its_own_run_once());
    work_dispatch::queued_t2_clear_children(
        concat!(
            module_path!(),
            "::native_8148_completion_records_only_its_own_run_once_pg"
        ),
        0..13,
    );
    work_dispatch::queued_t2_clear_children(
        concat!(
            module_path!(),
            "::native_8148_completion_records_only_its_own_run_once_pg"
        ),
        17..19,
    );
}

#[test]
fn failed_clear_keeps_membership_and_allows_stale_turn_recovery_pg() {
    if !work_dispatch::queued_t2_clear_child() {
        work_dispatch::queued_t2_clear_children(
            concat!(
                module_path!(),
                "::failed_clear_keeps_membership_and_allows_stale_turn_recovery_pg"
            ),
            13..17,
        );
    }
}

#[tokio::test]
async fn codex_clear_accepts_only_the_captured_pending_pane_binding_pg() {
    use crate::db::dispatched_sessions::{
        hosted_execution::{HostedState, test_support as host},
        rotation_selector::{SelectorClear, capture_selector_pg, clear_selector_pg},
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut owner = host::owner("1018401");
    owner.provider = "codex".into();
    let mut execution = host::record(&owner, "launch", HostedState::Bound);
    execution.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
    execution.state = HostedState::Pending;
    host::insert_session(&pool, &execution).await;
    let row = sqlx::query_scalar("SELECT id FROM sessions WHERE channel_id = $1")
        .bind(&owner.channel_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let selector = capture_selector_pg(
        &pool,
        row,
        &owner.provider,
        &owner.discord_token_hash,
        &owner.channel_id,
        Some((&execution.execution_nonce, None)),
    )
    .await
    .unwrap()
    .unwrap();
    execution.state = HostedState::Bound;
    let mut changed = execution.clone();
    changed.location = Some(host::location("other-pane"));
    let request = uuid::Uuid::new_v4();
    for (current, expected) in [
        (&changed, SelectorClear::Changed),
        (&execution, SelectorClear::Cleared),
    ] {
        sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
            .bind(row)
            .bind(host::wire(current))
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            clear_selector_pg(&pool, &selector, request).await.unwrap(),
            expected
        );
    }
    assert_eq!(
        clear_selector_pg(&pool, &selector, request).await.unwrap(),
        SelectorClear::Cleared
    );
    pool.close().await;
    db.drop().await;
}

async fn completion_records_only_its_own_run_once() {
    use crate::db::session_transcripts::{
        RecentContextBoundary, RecentContextBoundaryKind, fetch_recent_channel_prompt_context,
        record_recent_context_boundary,
    };
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};

    let fixture = CompletionFixture::new().await;
    let pool = &fixture.pool;
    let shared = fixture.shared(1);
    let boundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: None,
    };
    for (index, (case, context)) in [
        ("shared", Some(true)),
        ("routine", Some(true)),
        ("covered", Some(true)),
        ("clear-fence", Some(false)),
        ("cancelled", None),
        ("unreadable", None),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 81480500 + index as u64;
        let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
        let snapshot = fixture
            .root
            .join("native-settlement")
            .join(id.namespace.replace('/', "~"))
            .join(format!("{channel}.json"));
        let channel = channel.to_string();
        let clear = || record_recent_context_boundary(Some(pool), &channel, &boundary);
        let turn_id = turn(&run);
        if case == "routine" {
            sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('native-completion', 'fixture', 'fixture')").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO routine_runs (id, routine_id, turn_id, result_json) VALUES ('run', 'native-completion', $1, $2)")
                .bind(&turn_id).bind(json!({"channel_id":channel})).execute(pool).await.unwrap();
        }
        let disposition = if case == "cancelled" {
            Disposition::Cancelled
        } else {
            Disposition::Executed
        };
        super::terminal::commit_fixture_effect(
            pool,
            &owner,
            &id,
            &f,
            Some("own answer"),
            disposition,
        )
        .await;
        match case {
            "clear-fence" => clear().await.unwrap(),
            "unreadable" => {
                std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, "").unwrap()
            }
            _ => {}
        }
        let rows = || {
            sqlx::query_as::<_, (i64, String, bool)>(
                "SELECT id, assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
            )
            .bind(&turn_id)
            .fetch_all(pool)
        };
        let port = NativeEffectPorts::new(&shared);
        owner.lock().await.claim_effect(&id).await.unwrap().unwrap();
        let failed_ack = Watch::new(
            &snapshot,
            Plan {
                fail: vec![Step::CreateTemp],
                ..Default::default()
            },
        );
        assert!(port.drive(&owner, &id).await.is_err(), "{case}");
        assert_eq!(failed_ack.count(Step::CreateTemp), 1, "{case}");
        drop(failed_ack);
        let saved = rows().await.unwrap();
        assert_eq!(saved.len(), usize::from(context.is_some()), "{case}");
        if let Some(expected) = context {
            let (_, body, channel_context) = &saved[0];
            assert!(
                body.contains("own answer") && body.contains("continued answer"),
                "{case}: {body}"
            );
            assert!(!body.contains("earlier answer"), "{case}: {body}");
            assert_eq!(*channel_context, expected, "{case}");
        }
        let cleared = matches!(case, "covered" | "clear-fence");
        if cleared {
            clear().await.unwrap();
        }
        for _ in 0..2 {
            assert!(port.drive(&owner, &id).await.unwrap(), "{case}");
            assert_eq!(rows().await.unwrap(), saved, "{case}");
        }
        if cleared {
            let (pairs, pending) = fetch_recent_channel_prompt_context(pool, &channel, 3)
                .await
                .unwrap();
            assert_eq!(pending.unwrap().kind, boundary.kind, "{case}");
            assert_eq!(pairs.len(), usize::from(case == "covered"), "{case}");
            if let Some(pair) = pairs.first() {
                assert_eq!(pair.user_message, run.user_text);
                assert_eq!(pair.assistant_message, saved[0].1);
            }
        }
    }
    fixture.close().await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudeResultBatch {
    Original,
    Reordered,
    SharedUuid,
    MissingUuid,
    SingleWithoutUuid,
    DuplicateResult,
    MismatchedSource,
    OrdinaryReordered,
    OrdinarySharedUuid,
    PastLimitClaimsChild,
}

#[tokio::test]
async fn native_claude_tool_offsets_persist_pg() {
    use ClaudeResultBatch::Original;
    check_native_claude_tool_offsets(&[
        (855601, "herdr_core", None, true, Original),
        (855602, "tmux", Some(855600), true, Original),
        (855603, "herdr_core", None, false, Original),
    ])
    .await;
}

#[tokio::test]
async fn native_claude_result_uuid_survives_reordering_pg() {
    use ClaudeResultBatch::*;
    check_native_claude_tool_offsets(&[
        (855604, "herdr_core", None, true, Reordered),
        (855605, "herdr_core", None, true, Original),
        (855606, "herdr_core", None, true, SharedUuid),
        (855607, "herdr_core", None, true, MissingUuid),
        (855608, "herdr_core", None, true, SingleWithoutUuid),
        (855609, "herdr_core", None, true, DuplicateResult),
        (855610, "herdr_core", None, true, MismatchedSource),
        (855611, "herdr_core", None, true, OrdinaryReordered),
        (855612, "herdr_core", None, true, OrdinarySharedUuid),
        (855613, "herdr_core", None, true, PastLimitClaimsChild),
    ])
    .await;
}

async fn check_native_claude_tool_offsets(
    cases: &[(u64, &str, Option<u64>, bool, ClaudeResultBatch)],
) {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use crate::services::turn_orchestrator::native_settlement::{Receipt, ReceiptKind};
    use ClaudeResultBatch::*;
    use sha2::{Digest, Sha256};

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let started_at = "2026-12-05T03:00:00.100Z";
    let prompt = |id, body, timestamp: Option<&str>| {
        json!({"type":"user","uuid":id,"sessionId":"native","timestamp":timestamp,
            "message":{"role":"user","content":body}})
    };
    let assistant = |id: &str, block, timestamp: Option<&str>| {
        json!({"type":"assistant","uuid":id,"sessionId":"native","apiBlockIndex":0,
            "timestamp":timestamp,"message":{"id":id,"role":"assistant","model":"claude-sonnet","content":[block]}})
    };
    let tool = |id, span_id: Option<&str>, timestamp| {
        assistant(
            id,
            json!({"type":"tool_use","id":span_id,"name":"Bash","input":{"command":"pwd"}}),
            timestamp,
        )
    };
    let finished = |span_id: &str, timestamp: &str| {
        json!({"type":"user","sessionId":"native","timestamp":timestamp,"message":{"role":"user",
            "content":[{"type":"tool_result","tool_use_id":span_id,"content":"done"}]}})
    };
    let close = json!({"type":"system","subtype":"turn_duration","sessionId":"native"});
    for &(channel, host, parent, timed, batch) in cases {
        let opener_time = timed.then_some(started_at);
        let mut run = b2b_context(channel, channel + 1);
        if let Some(parent) = parent {
            let thread = ChannelId::new(channel);
            remember_thread_parent_for_tests(thread, ChannelId::new(parent));
            run.channel_name = Some(
                crate::services::discord::session_runtime::synthetic_thread_channel_name(
                    "fixture", thread,
                ),
            );
        }
        let (f, id, owner) = super::terminal::effect_fixture_with_context(
            &shared,
            &fixture.root.join(format!("{channel}.json")),
            channel,
            run.user_msg_id,
            true,
            json!({"host":host,"owner":"fixture-pane","root":fixture._runtime.path(),"execution_nonce":"incarnation-1"}),
            Some(run.stored()),
        )
        .await;
        b2b_active(&f, &shared).await;
        let source = f.ticket.source.as_ref().unwrap();
        let agent_call = |span: &str, name, description| {
            json!({
                "type":"tool_use","id":span,"name":name,"input":{"description":description}
            })
        };
        let mut a = assistant(
            "agent-a",
            agent_call("toolu_agent_a", "Agent", "first child"),
            Some("2026-12-05T03:00:00.300Z"),
        );
        let past_limit = matches!(batch, OrdinaryReordered | PastLimitClaimsChild);
        let ordinary = past_limit || batch == OrdinarySharedUuid;
        let shared_uuid = matches!(batch, SharedUuid | OrdinarySharedUuid);
        let b = if ordinary {
            json!({"type":"tool_use","id":"toolu_agent_b","name":"Bash","input":{"command":"pwd"}})
        } else {
            agent_call("toolu_agent_b", "Task", "second child")
        };
        let mut records = vec![
            prompt("before", "earlier prompt", Some("2026-12-05T02:59:00Z")),
            tool("earlier", Some("toolu_earlier"), Some(started_at)),
            close.clone(),
            prompt("own", "한국어 원본 입력", opener_time),
            tool("first", Some("toolu_first"), Some(started_at)),
            finished("toolu_first", "2026-12-05T03:00:00.250Z"),
        ];
        let b_uuid = if shared_uuid {
            a["message"]["content"].as_array_mut().unwrap().push(b);
            records.push(a);
            "agent-a"
        } else {
            records.push(a);
            if past_limit {
                records.extend((0..64).map(|i| {
                    let call = agent_call(&format!("toolu_pad_{i}"), "Agent", "pad");
                    assistant(&format!("pad-{i}"), call, None)
                }));
            }
            records.push(assistant("agent-b", b, Some("2026-12-05T03:00:00.400Z")));
            "agent-b"
        };
        let result_a = json!({"type":"tool_result","tool_use_id":"toolu_agent_a","content":"done"});
        let mut result_b =
            json!({"type":"tool_result","tool_use_id":"toolu_agent_b","content":"done"});
        if !ordinary {
            result_b["sourceToolAssistantUUID"] = json!(b_uuid);
            result_b["toolUseResult"] =
                json!({"agentId":"child-b","isAsync":true,"totalDurationMs":20,"totalTokens":1});
        }
        let content = match batch {
            Reordered => vec![result_b, result_a],
            OrdinaryReordered | PastLimitClaimsChild => {
                let mut pad = json!({"type":"tool_result","tool_use_id":"toolu_pad_63"});
                if batch == PastLimitClaimsChild {
                    pad["toolUseResult"] = json!({"agentId":"child-a"});
                }
                vec![result_b, pad, result_a]
            }
            SingleWithoutUuid => vec![result_a],
            DuplicateResult => vec![result_a.clone(), result_b, result_a],
            _ => vec![result_a, result_b],
        };
        let mut result = json!({"type":"user","sessionId":"native","timestamp":"2026-12-05T03:00:01.300Z",
            "toolUseResult":{"agentId":"child-a","totalDurationMs":415,"totalTokens":23},
            "message":{"role":"user","content":content}});
        if !matches!(batch, MissingUuid | SingleWithoutUuid) {
            result["sourceToolAssistantUUID"] = json!(if batch == MismatchedSource {
                "other"
            } else {
                "agent-a"
            });
        }
        let notice_span = if parent.is_some() {
            ""
        } else {
            "<tool-use-id>toolu_agent_b</tool-use-id>"
        };
        records.extend([
            json!({"type":"progress","sessionId":"native","parentToolUseID":"toolu_agent_a",
            "data":{"type":"agent_progress","agentId":"unrelated-child","message":{
                "type":"assistant","sessionId":"different-parent-session",
                "message":{"content":[{"type":"tool_use","id":"toolu_foreign_progress","name":"Read"}]}
            }}}),
            result,
            json!({"type":"attachment","uuid":"notice-b","sessionId":"native","attachment":{
                "type":"queued_command","commandMode":"task-notification",
                "origin":{"kind":"task-notification"},
                "prompt":format!("<task-notification><task-id>child-b</task-id>\
                    {notice_span}<status>completed</status>\
                    <summary>Agent \"second child\" finished</summary><usage>\
                    <subagent_tokens>37800</subagent_tokens><tool_uses>1</tool_uses>\
                    <duration_ms>2046</duration_ms></usage></task-notification>")}}),
            tool(
                "second",
                Some("toolu_second"),
                Some("2026-12-05T03:00:01.456Z"),
            ),
            finished("toolu_second", "2026-12-05T03:00:01.400Z"),
            tool("untimed", Some("toolu_untimed"), None),
            finished("toolu_untimed", "2026-12-05T03:00:01.500Z"),
            tool(
                "reversed",
                Some("toolu_reversed"),
                Some("2026-12-05T03:00:00.099999Z"),
            ),
            tool("unidentified", None, Some("2026-12-05T03:00:02.100Z")),
            assistant("answer", json!({"type":"text","text":"own answer"}), None),
            close.clone(),
            prompt("after", "later prompt", None),
            tool("later", Some("toolu_later"), None),
            close.clone(),
        ]);
        let transcript: String = records.iter().map(|record| format!("{record}\n")).collect();
        std::fs::write(&source.transcript, &transcript).unwrap();
        let child_dir = source.transcript.with_extension("").join("subagents");
        std::fs::create_dir_all(&child_dir).unwrap();
        for (agent, id, at) in [
            ("child-a", "toolu_child_a", "2026-12-05T03:00:00.500Z"),
            ("child-b", "toolu_child_b", "2026-12-05T03:00:00.600Z"),
        ] {
            let child = |id, at| {
                json!({
                    "type":"assistant","isSidechain":true,"agentId":agent,"sessionId":"native",
                    "timestamp":at,"message":{"role":"assistant","content":[
                        {"type":"tool_use","id":id,"name":"Read","input":{"file_path":"child-private-argument"}},
                        {"type":"text","text":"not the parent answer"}
                    ]}
                })
            };
            let outside = child("toolu_after_run", "2026-12-05T03:00:06Z");
            let mut inside = child(id, at);
            if agent == "child-b" && opener_time.is_none() {
                inside["sessionId"] = json!("different-parent-session");
            }
            let mut wrong_parent = child("toolu_wrong_parent", at);
            wrong_parent["parentToolUseID"] = json!("different-parent-tool");
            std::fs::write(
                child_dir.join(format!("agent-{agent}.jsonl")),
                format!(
                    "{inside}\n{wrong_parent}\n{}\n{outside}\n",
                    finished(id, "2026-12-05T03:00:00.700Z")
                ),
            )
            .unwrap();
        }

        let binding = SourceBinding {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            source: SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
        };
        let hash = hex::encode(Sha256::digest(transcript.as_bytes()));
        let (_, projection) = Projection::reopen(binding, transcript.len() as u64, &hash).unwrap();
        let registrations = owner.lock().await.native_evidence_registrations();
        let analysis = projection.unwrap().analyze(&registrations).unwrap();
        let [evidence] = analysis.evidence.as_slice() else {
            panic!("expected one verified run for {host} in {channel}: {analysis:?}");
        };
        let (member, end) = evidence.membership_range.unwrap();
        let revision = crate::db::session_transcripts::capture_native_transcript_revision(
            &fixture.pool,
            &turn(&run),
            &run.channel_id.to_string(),
        )
        .await
        .unwrap();
        {
            let mut store = owner.lock().await;
            let bound = store
                .settlement()
                .attempt(&id)
                .unwrap()
                .phase
                .source()
                .unwrap();
            let receipt = Receipt {
                source: bound.source.clone(),
                generation: bound.generation,
                kind: ReceiptKind::User,
                row: member,
                end,
            };
            let hash = hex::encode(Sha256::digest("한국어 원본 입력".as_bytes()));
            assert!(
                store
                    .record_exact_receipt(
                        &id,
                        &f.ticket,
                        receipt,
                        "own",
                        &hash,
                        transcript.len() as u64
                    )
                    .await
                    .unwrap()
            );
            let (command, payload) = capture_evidence(
                store.settlement().attempt(&id).unwrap(),
                &id,
                evidence,
                None,
                Some(revision),
                true,
            )
            .unwrap();
            store
                .publish_effect(id.clone(), command, payload)
                .await
                .unwrap();
        }
        NativeEffectPorts::new(&shared)
            .drive(&owner, &id)
            .await
            .unwrap();

        let (answer, events): (String, serde_json::Value) = sqlx::query_as(
            "SELECT assistant_message, events_json FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(turn(&run))
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        let tools = events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "tool_use")
            .filter(|event| !event["span_id"].to_string().contains("toolu_pad_"));
        let actual: Vec<_> = tools
            .map(|event| {
                (
                    event.get("span_id").cloned(),
                    event.get("offset_ms").cloned(),
                    event.get("parent_span_id").cloned(),
                )
            })
            .collect();
        let owns_shared = matches!(
            batch,
            Original | Reordered | SingleWithoutUuid | OrdinaryReordered
        );
        let rows = events.as_array().unwrap();
        let agent = rows
            .iter()
            .find(|e| e["span_id"] == "toolu_agent_a")
            .unwrap();
        assert_eq!(
            agent.get("exec_ms").cloned(),
            owns_shared.then(|| json!(415)),
            "{channel}"
        );
        assert_eq!(
            agent.get("tokens").cloned(),
            owns_shared.then(|| json!(23)),
            "{channel}"
        );
        let expected = [
            (Some("toolu_first"), Some(0), None),
            (Some("toolu_agent_a"), Some(200), None),
            (Some("toolu_child_a"), Some(400), Some("toolu_agent_a")),
            (
                Some("toolu_agent_b"),
                Some(if shared_uuid { 200 } else { 300 }),
                None,
            ),
            (Some("toolu_child_b"), Some(500), Some("toolu_agent_b")),
            (Some("toolu_second"), Some(1356), None),
            (Some("toolu_untimed"), None, None),
            (Some("toolu_reversed"), None, None),
            (None, Some(2000), None),
        ]
        .into_iter()
        .filter(|(id, _, _)| match *id {
            Some("toolu_child_a") => owns_shared,
            Some("toolu_child_b") => timed && !ordinary && batch != SingleWithoutUuid,
            _ => true,
        })
        .map(|(id, offset, parent)| {
            (
                id.map(|id| json!(id)),
                opener_time.and(offset).map(|ms| json!(ms)),
                parent.map(|id| json!(id)),
            )
        })
        .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{host} in {channel}: {events}");
        let notified = !ordinary;
        let agent = rows
            .iter()
            .find(|e| e["span_id"] == "toolu_agent_b")
            .unwrap();
        assert_eq!(
            (agent.get("exec_ms"), agent.get("tokens")),
            (
                Some(&json!(match (notified, shared_uuid) {
                    (true, _) => 2046,
                    (false, true) => 1000,
                    (false, false) => 900,
                })),
                notified.then(|| json!(37800)).as_ref()
            ),
            "{channel}"
        );
        for event in rows
            .iter()
            .filter(|e| e["span_id"] != "toolu_agent_a" && e["span_id"] != "toolu_agent_b")
        {
            let expected = match event["span_id"].as_str() {
                Some("toolu_first") => Some(150),
                Some("toolu_child_a") => Some(200),
                Some("toolu_child_b") => Some(100),
                _ => None,
            };
            assert_eq!(
                event.get("exec_ms").cloned(),
                expected.map(|ms| json!(ms)),
                "{channel}: {event}"
            );
            assert!(event.get("tokens").is_none());
        }
        assert_eq!(
            rows.iter().find(|e| e["kind"] == "assistant").unwrap()["model"],
            "claude-sonnet"
        );
        assert_eq!(answer, "own answer");
        assert!(!events.to_string().contains("child-private-argument"));
    }
    fixture.close().await;
}

#[tokio::test]
async fn native_completion_keeps_the_input_checkmark_across_reconciliation_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::turn_view_reconciler::{
        note_intake_turn_cleared, note_intake_turn_completed,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::collections::BTreeSet;

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(2);
    let (f, id, owner, run) = fixture
        .primary(&shared, 1_430_000_000_000_008_487, |_| {})
        .await;
    let generation = shared.restart.current_generation;
    let _owned = force_channels(&[(run.channel_id, ClaudeTui)]);
    let target =
        work_dispatch::queued_view(&shared, run.channel_id, run.user_msg_id, generation).await;
    let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
    assert!(
        crate::services::discord::turn_view_reconciler::note_intake_turn_started_current(
            &shared,
            &http,
            target.channel_id,
            target.message_id,
            "fixture",
        )
        .await
    );
    use crate::services::discord::safety_refusal_card::refused;
    let api = crate::services::discord::admin_host_guard::tests::Recorder::start().await;
    refused(run.channel_id, "before", None);
    refused(run.channel_id, "second", Some(api.http.clone()))
        .unwrap()
        .await
        .unwrap();
    fixture
        .commit(&owner, &id, &f, Some("restored answer"))
        .await;
    assert!(
        await_within(NativeEffectPorts::new(&shared).drive(&owner, &id), WAIT_CAP)
            .await
            .unwrap()
    );
    assert!(api.take().iter().any(|call| call.starts_with("PATCH ")
        && call.contains(&format!("/channels/{}/messages/900001", run.channel_id))));
    assert!(refused(run.channel_id, "after", Some(api.http.clone())).is_none());
    for _ in 0..3 {
        assert!(
            await_within(
                note_intake_turn_completed(
                    &shared,
                    &http,
                    target.channel_id,
                    target.message_id,
                    generation,
                    "late_completion",
                ),
                WAIT_CAP,
            )
            .await
        );
    }
    assert!(
        await_within(
            note_intake_turn_cleared(
                &shared,
                &http,
                target.channel_id,
                target.message_id,
                generation,
                "clear",
            ),
            WAIT_CAP,
        )
        .await
    );

    let mut visible = BTreeSet::new();
    for op in shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target == target)
    {
        if op.emoji == '✅' {
            assert!(
                op.add && !visible.contains(&'✅'),
                "the completed input's checkmark changed"
            );
        }
        if op.add {
            visible.insert(op.emoji);
        } else {
            visible.remove(&op.emoji);
        }
    }
    fixture.close().await;
    assert_eq!(
        visible,
        BTreeSet::from(['✅']),
        "the first input still has stale reactions"
    );
}

#[tokio::test]
async fn native_8148_completion_empty_boot_settles_its_origins_once_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let channel = 81480520;
    let (f, id, owner, run) = fixture
        .primary(&shared, channel, |run| {
            run.user_text = "DISPATCH: unrelated native boot quote".into();
            run.input_origin_ids = vec!["native-receipt-origin".into()];
        })
        .await;
    let turn_id = turn(&run);
    fixture.commit(&owner, &id, &f, None).await;
    drop(owner);
    drop(shared);

    let shared = fixture.shared(2);
    let before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL",
    )
    .bind(&turn_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(before, 0);
    let owner = super::native_redesign_red::r3_channel(&shared, channel).await;
    let port = NativeEffectPorts::new(&shared);
    assert!(port.drive(&owner, &id).await.unwrap());
    let revision = owner.lock().await.settlement().revision();
    let origins: Vec<String> =
        sqlx::query_scalar("SELECT consumed_origin_ids FROM turns WHERE turn_id=$1")
            .bind(&turn_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(
        origins,
        [
            "native-receipt-origin".to_string(),
            crate::db::turns::discord_delivery_origin(channel, channel + 1)
        ]
    );
    assert!(port.drive(&owner, &id).await.unwrap());
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    assert_eq!(transcript(&fixture.pool, &turn_id).await, None);
    fixture.close().await;
}

#[tokio::test]
async fn native_8148_fix1_boot_dynamic_channel_transcript_pg() {
    use crate::logging::pg_census::test_access::{acquire_census, census_pool};

    let fixture = CompletionFixture::new().await;
    let measured = census_pool(&fixture.db.database_url, 4).await;
    let open = |generation| {
        super::native_redesign_red::r3_boot(
            fixture.root.parent().unwrap(),
            &fixture.singleton,
            &measured,
            generation,
        )
    };
    let (dispatch, acquires) = acquire_census();
    let pool = &fixture.pool;
    sqlx::query("INSERT INTO agents (id, name) VALUES ('live-agent', 'Live agent')")
        .execute(pool)
        .await
        .unwrap();
    for (index, (case, primary, channel_offset, records)) in [
        ("primary", "primary", 0, true),
        ("alias", "new-primary", 0, true),
        ("foreign", "foreign", 500, false),
        ("unregistered-key", "different-primary", 0, false),
    ]
    .into_iter()
    .enumerate()
    {
        let shared = open(1);
        let key = format!("fixture-host:{case}");
        let (f, attempt, owner, run) = fixture
            .primary(&shared, 81480530 + index as u64, |run| {
                run.session_key = Some(key.clone())
            })
            .await;
        let channel = ChannelId::new(run.channel_id);
        assert!(
            !shared.core.lock().await.sessions.contains_key(&channel),
            "{case}"
        );
        assert!(
            crate::services::discord::adk_session::registered_channel_fallback_name(
                channel,
                &ProviderKind::Claude,
            )
            .is_none(),
            "{case}"
        );
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, agent_id, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, 'live-agent', 'claude', 'idle', 'discord_channel', $2, $3) RETURNING id",
        )
        .bind(format!("fixture-host:{primary}")).bind(&shared.token_hash)
        .bind((run.channel_id + channel_offset).to_string()).fetch_one(pool).await.unwrap();
        if case == "alias" {
            sqlx::query(
                "INSERT INTO session_key_aliases (session_key, session_id) VALUES ($1, $2)",
            )
            .bind(&key)
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        let turn_id = turn(&run);
        {
            let registry = crate::services::discord::health::HealthRegistry::new();
            registry.register("claude".into(), shared.clone()).await;
            let live = registry.live_turns(&ProviderKind::Claude, run.channel_id, None);
            let (live, unreadable) = live.await;
            let shown: Vec<_> = (live.iter())
                .map(|live| (live.turn.turn_id.as_str(), live.turn.agent_id.as_deref()))
                .collect();
            let owned = records.then_some((turn_id.as_str(), Some("live-agent")));
            assert_eq!(shown, Vec::from_iter(owned), "{case}: {unreadable:?}");
        }
        fixture
            .commit(&owner, &attempt, &f, Some("restored answer"))
            .await;
        drop(owner);
        drop(shared);
        let shared = open(2);
        let owner = super::native_redesign_red::r3_channel(&shared, run.channel_id).await;
        let driving = NativeEffectPorts::new(&shared);
        assert!(
            tracing::instrument::WithSubscriber::with_subscriber(
                driving.drive(&owner, &attempt),
                dispatch.clone()
            )
            .await
            .unwrap()
        );
        let stored = transcript(pool, &turn_id).await;
        if records {
            assert!(
                stored.is_some_and(|(body, context)| body.contains("restored answer") && context),
                "dynamic channel loses its transcript at boot: {case}"
            );
            let owner: Option<String> =
                sqlx::query_scalar("SELECT agent_id FROM session_transcripts WHERE turn_id = $1")
                    .bind(&turn_id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert_eq!(owner.as_deref(), Some("live-agent"), "{case}");
        } else {
            assert_eq!(stored, None, "{case}");
        }
        super::native_redesign_red::stop_shared(shared).await;
    }
    measured.close().await;
    fixture.close().await;
    let paths = [
        "native_completion.scope",
        "native_completion.transcript",
        "native_completion.selector",
        "native_completion.receipt",
    ];
    assert_eq!(
        paths.map(|path| acquires(path) > 0),
        [true; 4],
        "native completion census attribution {paths:?}, unscoped={}",
        acquires("unscoped")
    );
}

#[test]
fn native_8261_completion_stores_the_run_session_as_channel_selector_pg() {
    use crate::db::session_transcripts::{
        clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
    };
    use crate::services::tui_prompt_dedupe as dedupe;
    let _rotations = dedupe::lock_claude_session_rotations_for_tests();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build().unwrap().block_on(async {
            let fixture = CompletionFixture::new().await;
            let pool = &fixture.pool;
            for (i, case) in ["after-clear", "fresh", "boot", "cleared", "clear-boundary", "rotated", "foreign"].into_iter().enumerate() {
                let shared = fixture.shared(1);
                let channel_id = 82610500 + i as u64;
                let channel = ChannelId::new(channel_id);
                let channel_text = channel_id.to_string();
                let boundary = || record_recent_context_boundary(Some(pool), &channel_text, &CLEARED);
                let message = if case == "after-clear" {
                    boundary().await.unwrap();
                    let millis = chrono::Utc::now().timestamp_millis() + 1 - 1_420_070_400_000;
                    (millis as u64) << 22
                } else { channel_id + 1 };
                let target = json!({"host":"herdr_core","owner":"fixture-pane","root":fixture.root,"execution_nonce":"incarnation-1"});
                let key = format!("fixture-host:{case}");
                let mut context = b2b_context(channel_id, message);
                context.session_key = Some(key.clone());
                context.tmux_session_name = Some(format!("pane-{case}"));
                let (f, attempt, owner) = super::terminal::effect_fixture_with_context(
                    &shared, &fixture.root.join(format!("selector-{channel_id}.json")), channel_id, message, true, target,
                    Some(context.stored()),
                ).await;
                b2b_active(&f, &shared).await;
                let run = f.ticket.source.as_ref().unwrap().session_id.clone();
                let row_channel = channel_id + if case == "foreign" { 500 } else { 0 };
                sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
                    .bind(&key).bind(&shared.token_hash).bind(row_channel.to_string()).execute(pool).await.unwrap();
                if case != "boot" {
                    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, case).await;
                    shared.core.lock().await.sessions.get_mut(&channel).unwrap().cleared = case == "cleared";
                }
                if case == "clear-boundary" {
                    boundary().await.unwrap();
                }
                if case == "rotated" {
                    dedupe::record_claude_session_rotation(dedupe::ClaudeSessionRotation {
                        tmux_session_name: "pane-rotated".into(),
                        old_session_id: Some(run.clone()),
                        new_session_id: "moved-on".into(),
                        selector_followed: false,
                        left_session_ids: Vec::new(),
                    });
                }
                fixture.commit(&owner, &attempt, &f, Some("own answer")).await;
                let (shared, owner) = if case == "boot" {
                    drop(owner);
                    drop(shared);
                    let shared = fixture.shared(2);
                    let owner = super::native_redesign_red::r3_channel(&shared, channel_id).await;
                    (shared, owner)
                } else { (shared, owner) };
                let port = NativeEffectPorts::new(&shared);
                assert!(port.drive(&owner, &attempt).await.unwrap());
                if case == "after-clear" {
                    let revision = owner.lock().await.settlement().revision();
                    assert!(port.drive(&owner, &attempt).await.unwrap());
                    assert_eq!(owner.lock().await.settlement().revision(), revision);
                }
                let expected = match case {
                    "after-clear" | "fresh" | "boot" => Some(run),
                    "rotated" => Some("moved-on".to_string()),
                    _ => None,
                };
                let stored: (Option<String>, Option<String>) = sqlx::query_as("SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key = $1")
                    .bind(&key).fetch_one(pool).await.unwrap();
                assert_eq!(stored, (expected.clone(), expected.clone()), "{case}");
                let cached = shared.core.lock().await.sessions.get(&channel).and_then(|live| live.session_id.clone());
                assert_eq!(cached, expected.filter(|_| case != "boot"), "{case}");
                super::native_redesign_red::stop_shared(shared).await;
            }
            fixture.close().await;
        });
}

#[tokio::test]
async fn a_thread_turn_ends_as_its_parents_agent_unless_its_session_has_an_owner_pg() {
    use crate::db::agents::insert_agent_channels_for_tests;
    use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::turn_role;
    use crate::services::observability::events::test_capture::capture_async;

    let fixture = CompletionFixture::new().await;
    let live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let parent = 1_489_000_000_010_926_100_u64;
    let mut config = crate::config::Config::default();
    config.agents = serde_json::from_value(json!([{
        "id": "parent-agent", "name": "Parent", "provider": "claude",
        "channels": {"claude": {"id": parent.to_string()}}
    }]))
    .unwrap();
    crate::config_live_reload::install(config);
    let pool = &fixture.pool;
    insert_agent_channels_for_tests(pool, "parent-agent", None, None).await;
    insert_agent_channels_for_tests(pool, "session-owner", None, None).await;
    let shared = fixture.shared(1);
    let port = NativeEffectPorts::new(&shared);
    for (thread, owner, expected, settings) in [
        (parent + 1, None, "parent-agent", Some("parent-agent")),
        (parent + 2, Some("session-owner"), "session-owner", None),
    ] {
        let channel = ChannelId::new(thread);
        crate::services::channel_roles::config_projection::remember_thread_parent(
            channel,
            ChannelId::new(parent),
        );
        let key = format!("fixture-host:thread-{thread}");
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, $2, 'claude', 'idle', 'discord_channel', $3, $4)",
        )
        .bind(&key)
        .bind(owner)
        .bind(&shared.token_hash)
        .bind(thread.to_string())
        .execute(pool)
        .await
        .unwrap();
        let (input, id, attempt_owner, _) = fixture
            .primary(&shared, thread, |run| {
                run.session_key = Some(key.clone());
                run.logical_channel_id = Some(parent);
                run.thread_id = Some(thread);
            })
            .await;
        fixture
            .commit(&attempt_owner, &id, &input, Some("done"))
            .await;
        let (ended, events) = capture_async(port.drive(&attempt_owner, &id)).await;
        assert!(ended.unwrap());
        let agents: Vec<_> = events
            .iter()
            .filter(|event| event.event_type == "agent_quality_event")
            .map(|event| event.payload["agent_id"].as_str())
            .collect();
        assert_eq!(agents, [Some(expected)]);
        let role = turn_role(Some(pool), channel, None, Some(&key)).await;
        assert_eq!(
            role.binding.map(|binding| binding.role_id).as_deref(),
            settings
        );
    }
    super::native_redesign_red::stop_shared(shared).await;
    drop(live);
    fixture.close().await;
}

mod live_turn {
    use super::*;
    use crate::services::discord::turn_finalizer::live_turn::{changed, read};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::Value;
    use sqlx::postgres::PgListener;
    use std::time::Duration;

    async fn notice(listener: &mut PgListener) -> Value {
        let notice = await_within(listener.recv(), WAIT_CAP).await.unwrap();
        serde_json::from_str(notice.payload()).unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unchanged_running_turn_stays_quiet_and_closes_with_its_stored_id_pg() {
        let fixture = CompletionFixture::new().await;
        let shared = fixture.shared(1);
        let channel = 101_640_000;
        let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
        let mut listener = PgListener::connect_with(&fixture.pool).await.unwrap();
        listener.listen("adk_dashboard").await.unwrap();

        let live = read(&shared, channel, None).await.unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].turn.turn_id, turn(&run));
        assert_eq!(live[0].turn.user_message, run.user_text);

        let hint = |running: bool| json!({"agent_id":null,"channel_id":channel.to_string(),"running":running});
        changed(&shared, channel);
        let created = notice(&mut listener).await;
        assert_eq!(
            created,
            json!({"topic":"turn","id":turn(&run),"project_id":null,"op":"created",
            "revision":null,"hint":hint(true)})
        );
        for _ in 0..50 {
            changed(&shared, channel);
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(2500), listener.recv())
                .await
                .is_err()
        );

        fixture.commit(&owner, &id, &f, Some("own answer")).await;
        let port = NativeEffectPorts::new(&shared);
        assert!(port.drive(&owner, &id).await.unwrap());
        let stored = notice(&mut listener).await;
        assert_eq!(stored["id"], turn(&run));
        assert_eq!(
            (&stored["op"], &stored["hint"]),
            (&json!("updated"), &hint(false))
        );
        assert!(transcript(&fixture.pool, &turn(&run)).await.is_some());
        assert!(read(&shared, channel, None).await.unwrap().is_empty());
        sqlx::query("UPDATE session_transcripts SET assistant_message = 'stored again'")
            .execute(&fixture.pool)
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(2500), listener.recv())
                .await
                .is_err()
        );
        drop(listener);
        fixture.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_turn_that_ends_without_a_record_is_announced_as_deleted_pg() {
        let fixture = CompletionFixture::new().await;
        let shared = fixture.shared(1);
        let channel = 101_640_100;
        let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
        let mut listener = PgListener::connect_with(&fixture.pool).await.unwrap();
        listener.listen("adk_dashboard").await.unwrap();
        changed(&shared, channel);
        assert_eq!(notice(&mut listener).await["op"], "created");
        super::super::terminal::commit_fixture_effect(
            &fixture.pool,
            &owner,
            &id,
            &f,
            None,
            Disposition::Cancelled,
        )
        .await;
        let port = NativeEffectPorts::new(&shared);
        assert!(port.drive(&owner, &id).await.unwrap());
        let ended = notice(&mut listener).await;
        assert_eq!(
            (&ended["id"], &ended["op"]),
            (&json!(turn(&run)), &json!("deleted"))
        );
        assert_eq!(ended["hint"]["running"], false);
        drop(listener);
        fixture.close().await;
    }
}
