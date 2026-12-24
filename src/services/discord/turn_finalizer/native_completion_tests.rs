use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::inflight;
use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::record;
use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_terminal::read_probe::after_next_read;
use crate::services::discord::{
    receipt_settle,
    turn_finalizer::native_effects::{NativeEffectPorts, capture_evidence},
};
use crate::services::tui_input::human_frame::history::v2::native::{Outcome, Settlement};
use crate::services::tui_o::writer::input_facts::native::Evidence;
use serde_json::json;
use sqlx::PgPool;
use std::path::PathBuf;

const NS: &str = "native-fixture";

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
            "replaced",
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
        json!({"host":"herdr","owner":"fixture-pane","root":runtime,"execution_nonce":"incarnation-1"}),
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
        let mut row = b2b_row(&f);
        row.runtime_kind = Some(ClaudeTui);
        inflight::save_inflight_state(&row).unwrap();
        let row = on_disk(channel).unwrap();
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
                (!observe).then(|| row.clone()),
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
            (!observe).then(|| row.clone()),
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
                if case == "replaced" {
                    let mut next = row.clone();
                    next.turn_nonce = Some("after-refusal".into());
                    next.hosted_execution_nonce = Some("next-execution".into());
                    inflight::save_inflight_state(&next).unwrap();
                    assert!(on_disk(channel).unwrap().save_generation > row.save_generation);
                }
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
            assert_eq!(
                on_disk(channel).unwrap().save_generation,
                row.save_generation
            );
            assert!(!store.settlement().queue_eligible(&id));
        }
        if case == "replaced" {
            assert_eq!(
                on_disk(channel).unwrap().turn_nonce.as_deref(),
                Some("after-refusal")
            );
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
        use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
        let mut failures = Vec::new();
        for variant in variants {
            let home = tempfile::tempdir().unwrap();
            let output = herdr::child_command(path, T2_CHANNEL + variant, home.path())
                .env_remove(crate::services::tui_o::cutover::test_override::AS_CHILD_ENV)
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
        use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
        use crate::services::tui_o::cutover::test_override::CHANNELS_ENV;

        if !herdr::is_child() {
            return false;
        }
        let channels: serde_json::Value =
            serde_json::from_str(&std::env::var(CHANNELS_ENV).unwrap()).unwrap();
        let channel = channels[0][0].as_u64().unwrap();
        assert!((T2_CHANNEL..T2_CHANNEL + 17).contains(&channel));
        let rig = herdr::P11TerminationRig::boot(channel);
        let install = rig.thread_installer();
        install();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .on_thread_start(install)
            .build()
            .unwrap()
            .block_on(async {
                if channel >= T2_CHANNEL + 2 {
                    restarted_unresolved_clear(&rig, channel).await;
                } else {
                    queued_t2_clear(&rig, channel, channel == T2_CHANNEL + 1).await;
                }
            });
        true
    }

    async fn restarted_unresolved_clear(
        rig: &crate::services::discord::krx_session_host_test_host::herdr_termination_rig::P11TerminationRig,
        channel: u64,
    ) {
        use super::super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve_at};
        use crate::services::discord::{
            commands::clear_channel_session_state, host_teardown_gate::test_support::channel_key,
            krx_session_host_test_host::herdr_termination_rig as herdr,
            turn_finalizer::native_effects::execution_context,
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
                    herdr::HostedState::Retired
                } else {
                    herdr::HostedState::Bound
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
                    "host": "herdr", "root": runtime, "owner": logical, "execution_nonce": herdr::EXECUTION,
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
                clear_idle(&shared).await;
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
        let mut input = inflight::InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            7,
            message,
            0,
            text.into(),
            Some("native".into()),
            Some(logical.into()),
            Some(source.transcript.display().to_string()),
            None,
            0,
        );
        input.session_key = Some(locator.clone());
        let context = execution_context(&input);
        let (attempt, reservation) = r3_reserve_at(
            &shared,
            channel,
            (message, text, (variant != 9).then_some(context)),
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
                history: Registry::at(fixture.root.join("injected_frames.json")),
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
                history: Registry::at(fixture.root.join("injected_frames.json")),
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
            assert!(on_disk(channel).is_none());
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
                    &owner,
                    &ProviderKind::Claude,
                    channel,
                    &attempt,
                    false,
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
                            herdr::NODE,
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
                history: Registry::at(fixture.root.join("injected_frames.json")),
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
                        None,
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
        if channel == T2_CHANNEL + 3 {
            input.born_generation = shared.restart.current_generation;
            input.turn_nonce = Some(format!("episode-{channel}"));
            input.hosted_execution_nonce = Some(herdr::EXECUTION.into());
            crate::services::discord::receipt_settle::record(
                Some(&fixture.pool),
                &input,
                crate::db::turns::TerminalOutcome::Completed,
                chrono::Utc::now(),
            )
            .await;
            let premature: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL)")
                .bind(&turn_id).fetch_one(&fixture.pool).await.unwrap();
            assert!(!premature, "legacy completion preempted native settlement");
        }
        drop(shared);
        let shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);

        let stamp = runtime.join(format!(
            "runtime/native-settlement/claude~{token}/{channel}.active"
        ));
        assert!(stamp.is_file());
        if channel == T2_CHANNEL + 2 {
            let recovery = shared.clone();
            crate::services::discord::herdr_terminate::probe_after_capture(Box::new(move || {
                Box::pin(async move {
                    let ports = crate::services::discord::commands::control::native::clear_ports();
                    (ports.resume)(&recovery, ChannelId::new(channel)).await;
                })
            }));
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
            [(herdr::SINGLE_PANE_TERMINATION.to_owned(), pane)]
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
        rig: &crate::services::discord::krx_session_host_test_host::herdr_termination_rig::P11TerminationRig,
        channel: u64,
        executed: bool,
    ) {
        use super::super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve};
        use crate::db::session_transcripts::capture_native_transcript_revision;
        use crate::domain::human_input::native_source::Source;
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::discord::{
            commands::clear_channel_session_state,
            host_teardown_gate::test_support::channel_key,
            krx_session_host_test_host::herdr_termination_rig as herdr,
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
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let _hosted = readiness.claim_for_test(channel);
        let channel_id = ChannelId::new(channel);
        let logical = "AgentDesk-claude-t2-clear";
        let locator = channel_key(&shared, logical);
        let _switches = rig
            .bind(
                &fixture.pool,
                &shared.token_hash,
                &locator,
                herdr::HostedState::Bound,
            )
            .await;
        let pane = rig
            .record(&shared.token_hash, &locator)
            .location
            .unwrap()
            .pane_id;
        let exact_close = [(herdr::SINGLE_PANE_TERMINATION.to_owned(), pane)];
        let selected = "native";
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
                "host": "herdr", "root": runtime, "owner": logical, "execution_nonce": herdr::EXECUTION,
            }),
            provider: "claude".into(),
            session_id: selected.into(),
            transcript: transcript_path,
            file: [dev, ino],
            offset: 0,
            binding_watermark: None,
        };
        let (attempt, reservation) =
            r3_reserve(&shared, channel, "t2-clear", &source, true, true).await;
        let owners = shared.restart.native_channel_owners.get().unwrap();
        owners
            .bind_source_for_tests(channel, &attempt, source.clone(), 1)
            .await
            .unwrap();
        r3_keyed(&shared, channel, &attempt, &reservation).await;
        let owner = owners.channel(channel).await.unwrap();
        let input = Fixture {
            ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
            history: Registry::at(fixture.root.join("injected_frames.json")),
            input: serde_json::Value::Null,
        };
        let (key, actor) = b2b_active(&input, &shared).await;
        let mut row = inflight::InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            7,
            key.user_msg_id,
            key.user_msg_id,
            "한국어 원본 입력".into(),
            Some(selected.into()),
            Some(logical.into()),
            Some(source.transcript.display().to_string()),
            None,
            0,
        );
        row.session_key = Some(locator.clone());
        row.turn_nonce = actor.turn_nonce().map(str::to_owned);
        row.born_generation = key.generation;
        row.hosted_execution_nonce = Some(herdr::EXECUTION.into());
        row.runtime_kind = Some(ClaudeTui);
        inflight::save_inflight_state(&row).unwrap();
        let row = on_disk(channel).unwrap();
        let turn_id = turn(&row);

        let waiting = key.user_msg_id + 1;
        let mailbox = shared.mailbox(channel_id);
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

        let evidence = proof_in(
            &input,
            &attempt.namespace,
            Some("queued T2"),
            Disposition::Executed,
        );
        let (start, end) = evidence.membership_range.unwrap();
        let receipt = owner::Receipt {
            source: owner::SourceId {
                path: source.transcript.display().to_string(),
                ino,
            },
            generation: key.generation,
            kind: owner::ReceiptKind::User,
            row: start,
            end,
        };
        let frame = hex::encode(Sha256::digest(row.user_text.as_bytes()));
        if executed {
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
                        receipt.clone(),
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
                &evidence,
                Some(row.clone()),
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
        if let Some(herdr::EndCheckPause { arrived, release }) = end_check {
            await_within(arrived, WAIT_CAP).await.unwrap();
            let mut state = owner.lock().await;
            let progress = state.settlement().clear_fence().unwrap();
            assert!(progress.cancelled());
            assert!(!progress.confirmed());
            assert!(take_reaction_cleanup_records().is_empty());
            begin_reaction_cleanup_recording();
            assert!(
                state
                    .record_exact_receipt(
                        &attempt,
                        &input.ticket,
                        receipt,
                        "own",
                        &frame,
                        evidence.range.1
                    )
                    .await
                    .is_err()
            );
            drop(state);
            release.send(()).unwrap();
        }
        let report = await_within(clear, WAIT_CAP).await.unwrap();
        assert!(report.confirmed(), "{report:?}");
        assert!(report.stopped_turn(), "{report:?}");
        let reactions: Vec<_> = take_reaction_cleanup_records()
            .iter()
            .map(|record| (record.message_id, record.emoji, record.add))
            .collect();
        let cleared = [(key.user_msg_id, '⏳', false)];
        assert_eq!(reactions, &cleared[usize::from(executed)..]);
        assert_eq!(report.discarded_count(), Some(1));
        assert_eq!(rig.writes(), exact_close);
        assert_eq!(
            herdr::row(&fixture.pool, &locator).await,
            Some((herdr::HostedState::Retired, herdr::EXECUTION.into())),
        );
        assert!(!herdr::held());
        assert!(mailbox.snapshot().await.cancel_token.is_none());
        assert!(on_disk(channel).is_none());
        assert!(queued(shared.clone()).await.is_empty());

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
            if end.locator == locator && end.execution.execution_nonce == herdr::EXECUTION));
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

    fn input(&self, channel: u64) -> Fixture {
        Fixture::at(self.root.join("injected_frames.json"), channel, true)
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
    ) -> (
        Fixture,
        crate::services::turn_orchestrator::native_settlement::AttemptId,
        super::terminal::EffectOwner,
        inflight::InflightTurnState,
    ) {
        let target = json!({"host":"herdr","owner":"fixture-pane","root":self.root,"execution_nonce":"incarnation-1"});
        let (fixture, id, owner) = super::terminal::effect_fixture(
            shared,
            &self.root.join(format!("completion-{channel}.json")),
            channel,
            true,
            target,
        )
        .await;
        b2b_active(&fixture, shared).await;
        let row = b2b_row(&fixture);
        (fixture, id, owner, row)
    }

    async fn commit(
        &self,
        owner: &super::terminal::EffectOwner,
        id: &crate::services::turn_orchestrator::native_settlement::AttemptId,
        input: &Fixture,
        row: &inflight::InflightTurnState,
        body: Option<&str>,
    ) {
        let evidence = proof_in(input, &id.namespace, body, Disposition::Executed);
        super::terminal::exact_member(
            owner,
            id,
            input,
            evidence.membership_range.unwrap().1,
            evidence.range.1,
        )
        .await;
        let revision = crate::db::session_transcripts::capture_native_transcript_revision(
            &self.pool,
            &turn(row),
            &row.channel_id.to_string(),
        )
        .await
        .unwrap();
        let mut store = owner.lock().await;
        let (command, payload) = capture_evidence(
            store.settlement().attempt(id).unwrap(),
            id,
            &evidence,
            Some(row.clone()),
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

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

fn on_disk(channel: u64) -> Option<inflight::InflightTurnState> {
    inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel)
}

#[tokio::test]
async fn native_completion_retires_only_its_unconfirmed_placeholder() {
    use crate::services::discord::busy_followup_retry_store as retries;
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::services::discord::{shared_state::test_rest, status_panel_orphan_store as orphans};
    use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

    use crate::services::discord::turn_finalizer::native_effects::stage_projection_for_tests;
    use crate::services::turn_orchestrator::native_settlement::EffectConfirmation;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = TestRuntimeRootGuard::new();
    let base = root.path().canonicalize().unwrap();
    let spinner = "⠋ 계속 처리 중";
    for (offset, (case, author, body, deletes)) in [
        ("delayed", 42, spinner, 2),
        ("direct", 42, spinner, 1),
        ("bound", 42, spinner, 1),
        ("rebound", 42, spinner, 1),
        ("result", 42, "final answer", 0),
        ("other", 43, spinner, 0),
    ]
    .into_iter()
    .enumerate()
    {
        let shared = b2b_shared(None);
        let channel = 1_430_000_000_000_009_432 + offset as u64 * 10;
        let f = Fixture::at(
            root.path().join(format!("runtime/{case}.json")),
            channel,
            true,
        );
        let anchor = channel + 2;
        let deny_once = AtomicBool::new(case == "delayed");
        let discord = MockDiscord::start_with(Arc::new(move |method, path| {
            if method.as_str() == "DELETE" && deny_once.swap(false, Ordering::SeqCst) {
                return Some((403, json!({"code":50013,"message":"Missing Permissions"})));
            }
            if method.as_str() != "GET" {
                return None;
            }
            if path.ends_with("/users/@me") {
                return Some((200, json!({"id":"42","username":"bot","discriminator":"0001","avatar":null,"bot":true})));
            }
            path.ends_with(&format!("/channels/{channel}/messages/{anchor}")).then(|| {
                (200, message_json(anchor, channel, author, body, "2026-10-02T00:00:00+00:00"))
            })
        })).await;
        let _http = (case != "delayed").then(|| test_rest::install(discord.http.clone()));
        let mut row = b2b_row(&f);
        row.current_msg_id = anchor;
        let retry_id = channel + 6;
        let provider = ProviderKind::Claude;
        if matches!(case, "delayed" | "bound" | "rebound") {
            row.busy_followup_retry_user_msg_id = retry_id;
            let id = if case == "rebound" {
                anchor + 1
            } else {
                anchor
            };
            retries::bind_notice_if_absent(&provider, channel, retry_id, id).unwrap();
            if case != "delayed" {
                retries::record_busy_retry(&provider, channel, retry_id, id).unwrap();
            }
        }
        inflight::save_inflight_state(&row).unwrap();
        if case == "bound" {
            let captured = on_disk(channel).unwrap();
            retries::fail_saves_for_tests(true);
            let (outcome, _) = shared.retire_native_row(&provider, &captured, false);
            retries::fail_saves_for_tests(false);
            assert_eq!(outcome, inflight::GuardedClearOutcome::IoError);
            assert_eq!(on_disk(channel).unwrap().current_msg_id, anchor);
            assert!(orphans::is_queued(
                &provider,
                &shared.token_hash,
                channel,
                anchor
            ));
            assert!(
                retries::load(&provider, channel, retry_id)
                    .unwrap()
                    .notice_bound
            );
        }
        assert!(!crate::services::tui_o::turn_mode::transcript_turns(
            channel
        ));
        let effect = blake3::hash(&channel.to_le_bytes());
        let retire = || stage_projection_for_tests(&shared, &base, &row, effect).unwrap();
        assert_eq!(retire(), EffectConfirmation::ProjectionRetired);
        assert!(on_disk(channel).is_none());
        assert_eq!(retire(), EffectConfirmation::ProjectionRetired);
        let queued =
            |id| orphans::is_queued(&ProviderKind::Claude, &shared.token_hash, channel, id);
        assert!(!queued(row.user_msg_id));
        if matches!(case, "bound" | "rebound") {
            let budget = retries::load(&provider, channel, retry_id).unwrap();
            assert_eq!(budget.busy_retry_count, 1);
            assert_eq!(budget.notice_bound, case == "rebound");
            assert_eq!(
                budget.notice_message_id,
                if case == "rebound" {
                    anchor + 1
                } else {
                    anchor
                }
            );
        }
        if case == "delayed" {
            assert!(retries::load(&provider, channel, retry_id).is_none());
            assert!(queued(anchor));
            let mut successor = row.clone();
            successor.turn_nonce = Some("successor".into());
            successor.user_msg_id += 10;
            inflight::save_inflight_state(&successor).unwrap();
            let drain = || orphans::drain(&discord.http, &shared, &provider, &shared.token_hash);
            assert_eq!(drain().await, 0);
            assert!(queued(anchor));
            assert!(discord.calls_for(channel).is_empty());
            successor.current_msg_id = anchor + 10;
            inflight::save_inflight_state(&successor).unwrap();
            assert_eq!(drain().await, 0);
            assert!(queued(anchor));
            assert_eq!(drain().await, 1);
        } else {
            poll_within(
                async || (!queued(anchor)).then_some(()).ok_or_else(|| case.into()),
                WAIT_CAP,
                "native placeholder retirement",
            )
            .await
            .unwrap();
        }
        assert!(!queued(anchor));
        assert_eq!(
            discord
                .calls_for(channel)
                .iter()
                .filter(|call| call.starts_with("DELETE")
                    && call.ends_with(&format!("/messages/{anchor}")))
                .count(),
            deletes,
            "{case}"
        );
    }
}

fn proof(f: &Fixture, body: Option<&str>, disposition: Disposition) -> Evidence {
    proof_in(f, NS, body, disposition)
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

fn durable(f: &Fixture, evidence: &Evidence) -> Settlement {
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let outcome = Outcome {
        disposition: evidence.disposition.clone(),
        range: Some([evidence.range.0, evidence.range.1]),
        extra: FromIterator::from_iter([("native_proof".into(), json!(evidence))]),
    };
    assert!(
        f.history
            .record_native_outcome(NS, &f.ticket, &outcome)
            .unwrap()
    );
    f.history.try_native_settlement(NS, &f.ticket).unwrap()
}

fn turn(row: &inflight::InflightTurnState) -> String {
    format!("discord:{}:{}", row.channel_id, row.user_msg_id)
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
        let (f, id, owner, mut row) = fixture.primary(&shared, 98790600 + index as u64).await;
        let key = format!("fixture-host:{case}");
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
            .bind(&key).bind(&shared.token_hash).bind(row.channel_id.to_string())
            .execute(&fixture.pool).await.unwrap();
        row.session_key = Some(key);
        inflight::save_inflight_state(&row).unwrap();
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
        fixture
            .commit(&owner, &id, &f, &row, Some("own answer"))
            .await;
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
        .bind(turn(&row))
        .fetch_optional(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(stored.is_some(), kept, "{case}: {stored:?}");
        if let Some((session, body)) = stored {
            assert_eq!(session, row.session_key);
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

    let fixture = CompletionFixture::new().await;
    let pool = &fixture.pool;
    let shared = fixture.shared(1);
    let boundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: None,
    };
    for (index, (case, context)) in [
        ("shared", Some(true)),
        ("routine", Some(false)),
        ("covered", Some(true)),
        ("clear-fence", Some(false)),
        ("cancelled", None),
        ("replaced", None),
        ("cleared", None),
        ("unreadable", None),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = ChannelId::new(81480500 + index as u64);
        let f = Fixture::at(
            fixture.root.join(format!("{case}.json")),
            channel.get(),
            true,
        );
        let mut row = b2b_row(&f);
        if case == "routine" {
            row.routine_presentation = row.routine_presentation.clone().isolate_run();
        }
        let key = TurnKey::new(channel, row.user_msg_id, row.born_generation)
            .with_episode_nonce(row.turn_nonce.as_deref());
        let channel = channel.to_string();
        let clear = || record_recent_context_boundary(Some(pool), &channel, &boundary);
        let turn_id = turn(&row);
        inflight::save_inflight_state(&row).unwrap();
        let disposition = if case == "cancelled" {
            Disposition::Cancelled
        } else {
            Disposition::Executed
        };
        let evidence = proof(&f, Some("own answer"), disposition);
        let settlement = durable(&f, &evidence);
        if case == "routine" {
            sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('native-completion', 'fixture', 'fixture')").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO routine_runs (id, routine_id, turn_id, result_json) VALUES ('run', 'native-completion', $1, $2)")
                .bind(&turn_id).bind(json!({"channel_id":channel})).execute(pool).await.unwrap();
        }
        match case {
            "replaced" => {
                let mut successor = row.clone();
                successor.turn_start_offset = Some(1);
                inflight::save_inflight_state(&successor).unwrap();
            }
            "cleared" => assert!(inflight::clear_inflight_state(
                &ProviderKind::Claude,
                row.channel_id
            )),
            "clear-fence" => clear().await.unwrap(),
            "unreadable" => {
                std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, "").unwrap()
            }
            _ => {}
        }
        let replay = || record(&shared, &settlement, &evidence, key, Some(&row), None);
        let rows = || {
            sqlx::query_as::<_, (i64, String, bool)>(
                "SELECT id, assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
            )
            .bind(&turn_id)
            .fetch_all(pool)
        };
        replay().await;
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
        let clears: &[bool] = match case {
            "covered" => &[true, false],
            "clear-fence" => &[false, true],
            _ => &[false],
        };
        for &clear_before_replay in clears {
            if clear_before_replay {
                clear().await.unwrap();
            }
            replay().await;
            assert_eq!(rows().await.unwrap(), saved, "{case}");
            if matches!(case, "covered" | "clear-fence") {
                let (pairs, pending) = fetch_recent_channel_prompt_context(pool, &channel, 3)
                    .await
                    .unwrap();
                assert_eq!(pending.unwrap().kind, boundary.kind, "{case}");
                assert_eq!(pairs.len(), usize::from(case == "covered"), "{case}");
                if let Some(pair) = pairs.first() {
                    assert_eq!(pair.user_message, row.user_text);
                    assert_eq!(pair.assistant_message, saved[0].1);
                }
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
        (855601, "herdr", None, true, Original),
        (855602, "tmux", Some(855600), true, Original),
        (855603, "herdr", None, false, Original),
    ])
    .await;
}

#[tokio::test]
async fn native_claude_result_uuid_survives_reordering_pg() {
    use ClaudeResultBatch::*;
    check_native_claude_tool_offsets(&[
        (855604, "herdr", None, true, Reordered),
        (855605, "herdr", None, true, Original),
        (855606, "herdr", None, true, SharedUuid),
        (855607, "herdr", None, true, MissingUuid),
        (855608, "herdr", None, true, SingleWithoutUuid),
        (855609, "herdr", None, true, DuplicateResult),
        (855610, "herdr", None, true, MismatchedSource),
        (855611, "herdr", None, true, OrdinaryReordered),
        (855612, "herdr", None, true, OrdinarySharedUuid),
        (855613, "herdr", None, true, PastLimitClaimsChild),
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
        let (f, id, owner) = super::terminal::effect_fixture(
            &shared,
            &fixture.root.join(format!("{channel}.json")),
            channel,
            true,
            json!({"host":host,"owner":"fixture-pane","root":fixture._runtime.path(),"execution_nonce":"incarnation-1"}),
        )
        .await;
        b2b_active(&f, &shared).await;
        let mut row = b2b_row(&f);
        if let Some(parent) = parent {
            let thread = ChannelId::new(channel);
            remember_thread_parent_for_tests(thread, ChannelId::new(parent));
            row.channel_name = Some(
                crate::services::discord::session_runtime::synthetic_thread_channel_name(
                    "fixture", thread,
                ),
            );
            inflight::save_inflight_state(&row).unwrap();
            row = on_disk(channel).unwrap();
        }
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
            &turn(&row),
            &row.channel_id.to_string(),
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
                Some(row.clone()),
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
        .bind(turn(&row))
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
    let (f, id, owner, mut row) = fixture.primary(&shared, 1_430_000_000_000_008_487).await;
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let _owned = force_channels(&[(row.channel_id, ClaudeTui)]);
    let target = work_dispatch::queued_view(
        &shared,
        row.channel_id,
        row.user_msg_id,
        row.born_generation,
    )
    .await;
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
    refused(row.channel_id, "before", None);
    refused(row.channel_id, "second", Some(api.http.clone()))
        .unwrap()
        .await
        .unwrap();
    fixture
        .commit(&owner, &id, &f, &row, Some("restored answer"))
        .await;
    assert!(
        await_within(NativeEffectPorts::new(&shared).drive(&owner, &id), WAIT_CAP)
            .await
            .unwrap()
    );
    assert!(api.take().iter().any(|call| call.starts_with("PATCH ")
        && call.contains(&format!("/channels/{}/messages/900001", row.channel_id))));
    assert!(refused(row.channel_id, "after", Some(api.http.clone())).is_none());
    let cleared = on_disk(row.channel_id).is_none();
    for _ in 0..3 {
        // A late watcher commit can carry the captured turn after the native row is gone.
        assert!(
            await_within(
                note_intake_turn_completed(
                    &shared,
                    &http,
                    target.channel_id,
                    target.message_id,
                    row.born_generation,
                    "tmux_watcher_terminal_commit",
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
                row.born_generation,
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
    assert!(
        cleared,
        "the restored turn completed and released its inflight row"
    );
    assert_eq!(
        visible,
        BTreeSet::from(['✅']),
        "the first input still has stale reactions"
    );
}

#[tokio::test]
async fn native_8148_completion_empty_boot_ignores_watcher_mirror_and_retries_once_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let channel = 81480520;
    let (f, id, owner, mut row) = fixture.primary(&shared, channel).await;
    let turn_id = turn(&row);
    row.terminal_delivery_committed = true;
    row.full_response = "wrong watcher outcome".into();
    row.user_text = "DISPATCH: unrelated native boot quote".into();
    row.input_origin_ids = vec!["native-receipt-origin".into()];
    inflight::save_inflight_state(&row).unwrap();
    let unavailable = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://fixture@127.0.0.1:1/unavailable")
        .unwrap();
    unavailable.close().await;
    assert!(
        !receipt_settle::record_or_stamp(
            Some(&unavailable),
            &row,
            crate::db::turns::TerminalOutcome::Completed,
        )
        .await
    );
    let row = on_disk(channel).unwrap();
    assert!(row.terminal_receipt.is_some());
    fixture.commit(&owner, &id, &f, &row, None).await;
    drop(owner);
    drop(shared);

    let shared = fixture.shared(2);
    assert!(!receipt_settle::settle_marked_row(&shared, &ProviderKind::Claude, channel).await);
    let (kept, _) = receipt_settle::settle_boot(&shared, vec![row.clone()]).await;
    assert!(kept.is_empty() && on_disk(channel).is_some());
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
    assert_eq!(origins, row.input_origin_ids);
    assert!(port.drive(&owner, &id).await.unwrap());
    assert_eq!(owner.lock().await.settlement().revision(), revision);
    assert_eq!(transcript(&fixture.pool, &turn_id).await, None);
    assert!(on_disk(channel).is_none());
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
        let (f, attempt, owner, mut row) = fixture.primary(&shared, 81480530 + index as u64).await;
        let channel = ChannelId::new(row.channel_id);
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
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id)
             VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3) RETURNING id",
        )
        .bind(format!("fixture-host:{primary}")).bind(&shared.token_hash)
        .bind((row.channel_id + channel_offset).to_string()).fetch_one(pool).await.unwrap();
        let key = format!("fixture-host:{case}");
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
        row.session_key = Some(key);
        let turn_id = turn(&row);
        inflight::save_inflight_state(&row).unwrap();
        fixture
            .commit(&owner, &attempt, &f, &row, Some("restored answer"))
            .await;
        drop(owner);
        drop(shared);
        let shared = open(2);
        let owner = super::native_redesign_red::r3_channel(&shared, row.channel_id).await;
        let driving = NativeEffectPorts::new(&shared);
        assert!(
            tracing::instrument::WithSubscriber::with_subscriber(
                driving.drive(&owner, &attempt),
                dispatch.clone()
            )
            .await
            .unwrap()
        );
        assert!(on_disk(row.channel_id).is_none());
        let stored = transcript(pool, &turn_id).await;
        if records {
            assert!(
                stored.is_some_and(|(body, context)| body.contains("restored answer") && context),
                "dynamic channel loses its transcript at boot: {case}"
            );
        } else {
            assert_eq!(stored, None, "{case}");
        }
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

/// A native turn leaves its run's session as the channel selector the next turn and a restart
/// resume; a user clear, a pane that moved on and another channel's row are left as they are.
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
                let target = json!({"host":"herdr","owner":"fixture-pane","root":fixture.root,"execution_nonce":"incarnation-1"});
                let (f, attempt, owner) = super::terminal::effect_fixture_at(
                    &shared, &fixture.root.join(format!("selector-{channel_id}.json")), channel_id, message, true, target,
                ).await;
                b2b_active(&f, &shared).await;
                let mut row = b2b_row(&f);
                let key = format!("fixture-host:{case}");
                let run = f.ticket.source.as_ref().unwrap().session_id.clone();
                let row_channel = channel_id + if case == "foreign" { 500 } else { 0 };
                sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
                    .bind(&key).bind(&shared.token_hash).bind(row_channel.to_string()).execute(pool).await.unwrap();
                row.session_key = Some(key.clone());
                row.tmux_session_name = Some(format!("pane-{case}"));
                inflight::save_inflight_state(&row).unwrap();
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
                        old_output_path: String::new(),
                        old_last_offset: 0,
                        new_session_id: "moved-on".into(),
                        new_output_path: String::new(),
                        observed_drain_frontier: 0,
                        polls_without_drain_progress: 0,
                        selector_followed: false,
                        left_session_ids: Vec::new(),
                    });
                }
                fixture.commit(&owner, &attempt, &f, &row, Some("own answer")).await;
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
            }
            fixture.close().await;
        });
}
