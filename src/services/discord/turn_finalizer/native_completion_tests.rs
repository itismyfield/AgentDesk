use crate::services::discord::turn_finalizer::terminal_handler::native_supply::native_completion::{hook_tests::RECORD_REGISTRY_LOCK, record};
use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::inflight;
use crate::services::discord::{receipt_settle, turn_finalizer::native_prepare::BootInputs};
use crate::services::tui_input::human_frame::history::v2::native::{Outcome, Settlement};
use crate::services::tui_o::writer::input_facts::native::Evidence;
use serde_json::json;
use sqlx::PgPool;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const NS: &str = "native-fixture";

mod settle_cases {
    use super::*;
    use crate::services::discord::turn_view_reconciler::TurnViewTarget;
    use poise::serenity_prelude::MessageId;

    fn view_path(fixture: &CompletionFixture, target: TurnViewTarget) -> PathBuf {
        fixture.root.join(format!(
            "discord_turn_view_reconciler/intake_user_message/{}-{}.json",
            target.channel_id.get(),
            target.message_id.get()
        ))
    }

    pub(super) fn queued_view(
        fixture: &CompletionFixture,
        shared: &SharedData,
        row: &inflight::InflightTurnState,
    ) -> TurnViewTarget {
        let target = TurnViewTarget::intake_user_message(
            ChannelId::new(row.channel_id),
            MessageId::new(row.user_msg_id),
        );
        crate::services::discord::runtime_store::atomic_write(
            &view_path(fixture, target),
            &json!({
                "version": 2, "provider": "claude", "kind": "intake_user_message",
                "channel_id": row.channel_id, "message_id": row.user_msg_id,
                "owner_generation": row.born_generation, "owner_turn_id": turn(&row),
                "applied": "queued", "identity_label": "intake", "token_hash": shared.token_hash,
            })
            .to_string(),
        )
        .unwrap();
        target
    }

    pub(super) async fn classifier_refusal(fixture: &CompletionFixture) -> (usize, usize) {
        for case in ["replaced", "observe"] {
            assert_eq!(refusal_case(fixture, case).await, (1, 0), "{case}");
        }
        refusal_case(fixture, "original").await
    }

    async fn refusal_case(fixture: &CompletionFixture, case: &str) -> (usize, usize) {
        use super::super::terminal::{EFFECT_NAMESPACE, effect_fixture_for, effect_store};
        use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
        use crate::services::discord::turn_finalizer::native_effects::{
            NativeEffectPorts, capture_classifier_result, capture_result,
        };
        use crate::services::discord::turn_view_reconciler::{
            note_intake_queue_marker_added, note_intake_turn_started_current,
        };
        use crate::services::tui_o::cutover::test_override::force_channels;
        use crate::services::turn_orchestrator::native_settlement::{self as owner, EffectReason};

        let observe = case == "observe";
        let generation = if case == "original" { 1 } else { 2 };
        let shared = fixture.shared(generation);
        let channel = 1_430_000_000_000_008_748 + 10 * (generation - 1 + u64::from(observe));
        let _owned = force_channels(&[(channel, ClaudeTui)]);
        let f = effect_fixture_for(
            &fixture.root.join(format!("refusal-{case}.json")),
            channel,
            Some(generation),
        );
        let (key, actor) = b2b_active(&f, &shared).await;
        let mut row = b2b_row(&f);
        row.runtime_kind = Some(ClaudeTui);
        inflight::save_inflight_state(&row).unwrap();
        let row = inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel).unwrap();
        let f = if observe {
            effect_fixture_for(&fixture.root.join("refusal-follower.json"), channel, None)
        } else {
            f
        };
        let message = MessageId::new(f.ticket.key["identity"]["primary"].as_u64().unwrap());
        let queued_generation = f.ticket.key["identity"]["queued_generation"]
            .as_u64()
            .unwrap();
        let target = TurnViewTarget::intake_user_message(key.channel_id, message);
        let view = view_path(fixture, target);
        let persisted =
            || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&view).unwrap()).unwrap();
        let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
        if case != "original" {
            let queued = fixture.shared(queued_generation);
            assert!(
                note_intake_queue_marker_added(
                    &queued,
                    &http,
                    key.channel_id,
                    message,
                    queued_generation,
                    '📬',
                    "refusal_fixture_queue",
                )
                .await
            );
            let saved = persisted();
            assert_eq!(
                (
                    saved["version"].as_u64(),
                    saved["applied"].as_str(),
                    saved["owner_generation"].as_u64()
                ),
                (Some(4), Some("queued"), Some(queued_generation))
            );
        }
        if !observe {
            if case == "replaced" {
                assert_ne!(row.born_generation, queued_generation);
            }
            assert!(
                note_intake_turn_started_current(
                    &shared,
                    &http,
                    key.channel_id,
                    message,
                    "refusal_fixture_start",
                )
                .await
            );
            let saved = persisted();
            assert_eq!(
                (
                    saved["version"].as_u64(),
                    saved["applied"].as_str(),
                    saved["owner_generation"].as_u64()
                ),
                (Some(1), Some("pending"), Some(row.born_generation))
            );
        }
        let pending_mark = if observe { '📬' } else { '⏳' };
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
        let end = opening + refusal.len() as u64;
        std::fs::write(
            &f.ticket.source.as_ref().unwrap().transcript,
            member + &refusal,
        )
        .unwrap();
        let evidence = Evidence::completed_for_test(
            EFFECT_NAMESPACE.into(),
            f.ticket.clone(),
            opening,
            (opening, opening, end),
            "own".into(),
            Disposition::Cancelled,
        );
        let runtime = fixture.root.parent().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
        let (mut store, id) = effect_store(&authority, runtime, &f, &evidence);
        let work = if observe {
            let prepared = NativePrepared::capture(
                &f.history,
                EFFECT_NAMESPACE,
                f.ticket.clone(),
                TurnKey::new(key.channel_id, message.get(), queued_generation),
                None,
                &shared,
            )
            .await
            .unwrap();
            prepared.any_key(&f.history).unwrap();
            let source = f.ticket.source.as_ref().unwrap();
            let batch = Observation {
                binding: SourceBinding {
                    channel_id: channel,
                    provider: ShadowProvider::Claude,
                    source: SourceId {
                        session_id: source.session_id.clone(),
                        path: source.transcript.clone(),
                        dev: source.file[0],
                        ino: source.file[1],
                    },
                },
                generation: 1,
                binding_seq: 1,
                revision: 1,
                through: end,
                registrations_fingerprint:
                    crate::services::tui_o::writer::input_facts::native::registrations_fingerprint(
                        &f.history.native_classification_registrations().unwrap(),
                    )
                    .unwrap(),
                devices: vec![],
                terminal: None,
                receipts: vec![],
                evidence: vec![evidence],
            };
            prepared
                .admit(&batch, &batch, 0, &source.target, &f.history, &shared)
                .await
                .unwrap()
        } else {
            NativeCleanup::effect_fixture(evidence, key, actor.clone(), row.clone()).unwrap()
        };
        let waiting = owner::AttemptId {
            namespace: id.namespace.clone(),
            key: "waiting-after-refusal".into(),
        };
        store
            .apply(
                store.settlement().epoch(),
                owner::SettlementEvent::Plan {
                    attempt: waiting.clone(),
                    ticket: owner::Ticket {
                        input: message.get() + 1,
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
        assert!(matches!(
            capture_result(store.settlement(), &id, &work)
                .unwrap()
                .1
                .reason,
            EffectReason::Outcome
        ));
        assert!(
            capture_classifier_result(store.settlement(), &id, &work, [opening + 1, end]).is_err()
        );
        let (command, capture) =
            capture_classifier_result(store.settlement(), &id, &work, [opening, end]).unwrap();
        assert_eq!(
            capture.reason,
            EffectReason::ClassifierRefused {
                notice_key: "own#safety_classifier".into()
            }
        );
        let port = NativeEffectPorts::new(&shared, Some(&work));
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
        assert!(
            !view.exists(),
            "refusal left a durable waiting view: {case}"
        );
        let original = shared.turn_view_reconciler.ops();
        let ops = original.iter().filter(|op| op.target == target);
        assert!(matches!(
            store.settlement().attempt(&waiting).unwrap().phase,
            owner::AttemptPhase::Planned { .. }
        ));
        let posted: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(posted, 0);
        (
            ops.clone()
                .filter(|op| op.emoji == pending_mark && !op.add)
                .count(),
            ops.filter(|op| op.emoji == '✅' && op.add).count(),
        )
    }

    pub(super) async fn queued_t2_clear(fixture: &CompletionFixture) -> Vec<i64> {
        use super::super::terminal::{EFFECT_NAMESPACE, effect_fixture_at, effect_store};
        use crate::services::discord::turn_finalizer::native_effects::{
            NativeEffectPorts, capture_result,
        };
        use crate::services::turn_orchestrator::native_settlement as owner;
        let runtime = fixture.root.parent().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
        let mut counts = Vec::new();
        for executed in [false, true] {
            let channel = 8691000 + u64::from(executed);
            let shared = fixture.shared(1);
            let f = effect_fixture_at(&fixture.root.join(format!("t2-{channel}.json")), channel);
            let (key, actor) = b2b_active(&f, &shared).await;
            let row = b2b_row(&f);
            let evidence = proof_in(
                &f,
                EFFECT_NAMESPACE,
                Some("queued T2"),
                Disposition::Executed,
            );
            let (mut store, id) = effect_store(&authority, runtime, &f, &evidence);
            let work = NativeCleanup::effect_fixture(evidence, key, actor, row.clone()).unwrap();
            let (command, capture) = capture_result(store.settlement(), &id, &work).unwrap();
            if executed {
                store
                    .publish_effect(id.clone(), command.clone(), capture.clone())
                    .await
                    .unwrap();
            }
            let owner = store.settlement();
            let attribution = owner.attempt(&id).unwrap().attribution.as_ref().unwrap();
            let removed = owner::ClearTargets {
                originals: [key.user_msg_id + 1].into_iter().collect(),
                ..Default::default()
            };
            let episode = owner::ClearEpisode {
                attempt: id.clone(),
                episode: attribution.owning_episode.clone().unwrap(),
                target: attribution.key.attempt.target.clone(),
            };
            let fence = owner::ClearFence {
                request: uuid::Uuid::new_v4(),
                epoch: owner.epoch(),
                revision: owner.revision(),
                episode: Some(episode.clone()),
                targets: removed.clone(),
                selector: owner::SelectorExpectation::VerifiedAbsent,
            };
            let epoch = owner.epoch();
            store
                .apply(
                    epoch,
                    owner::SettlementEvent::Clear(owner::ClearEvent::Fence(Box::new(fence))),
                )
                .unwrap();
            store.wait_commit().unwrap();
            let permit = store.settlement().clear_permit().unwrap();
            assert!(!store.settlement().clear_removal_ready());
            if !executed {
                let mut cancelled = capture.clone();
                cancelled.proof = None;
                store
                    .publish_effect(
                        id.clone(),
                        owner::Command::CommitControl(owner::Control::Cancelled { row: None }),
                        cancelled,
                    )
                    .await
                    .unwrap();
                store
                    .apply(
                        epoch,
                        owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
                            permit,
                            owner::ClearAck::Cancelled,
                        )),
                    )
                    .unwrap();
                store.wait_commit().unwrap();
                assert!(
                    store
                        .publish_effect(id.clone(), command, capture)
                        .await
                        .is_err()
                );
            }
            let port = NativeEffectPorts::new(&shared, Some(&work));
            while port.dispatch(&mut store, &id).await.unwrap().is_some() {}
            assert_eq!(store.settlement().pending_effects().count(), 0);
            assert!(store.settlement().clear_removal_ready());
            let mut other = episode.clone();
            other.target.execution_nonce = "successor".into();
            assert!(
                store
                    .apply(
                        epoch,
                        owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
                            permit,
                            owner::ClearAck::Host(owner::ClearHostResult::Ended(Box::new(other))),
                        ))
                    )
                    .is_err()
            );
            for ack in [
                owner::ClearAck::Removed(removed.clone()),
                owner::ClearAck::Selector(owner::SelectorResult::VerifiedAbsent),
            ] {
                store
                    .apply(
                        epoch,
                        owner::SettlementEvent::Clear(owner::ClearEvent::Ack(permit, ack)),
                    )
                    .unwrap();
                store.wait_commit().unwrap();
            }
            drop(store);
            let mut store = owner::ChannelStore::open(
                &authority,
                runtime,
                EFFECT_NAMESPACE,
                channel,
                Default::default(),
            )
            .unwrap();
            let epoch = store.settlement().epoch();
            let new_permit = store.settlement().clear_permit().unwrap();
            assert_ne!(new_permit, permit);
            let old_host = owner::SettlementEvent::Clear(owner::ClearEvent::Ack(
                permit,
                owner::ClearAck::Host(owner::ClearHostResult::Ended(Box::new(episode.clone()))),
            ));
            assert!(store.apply(epoch, old_host).is_err());
            let progress = store.settlement().clear_fence().unwrap();
            assert_eq!(
                progress.selector_result(),
                Some(owner::SelectorResult::VerifiedAbsent)
            );
            assert!(!progress.confirmed());
            store
                .commit_clear(owner::ClearEvent::Ack(
                    new_permit,
                    owner::ClearAck::Host(owner::ClearHostResult::Ended(Box::new(episode))),
                ))
                .await
                .unwrap();
            let clear = store.settlement().clear_fence().unwrap();
            assert_eq!(clear.discarded(), Some(&removed.originals));
            assert!(clear.confirmed());
            assert!(!store.settlement().queue_eligible(&id));
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM session_transcripts WHERE turn_id = $1")
                    .bind(turn(&row))
                    .fetch_one(&fixture.pool)
                    .await
                    .unwrap();
            counts.push(count);
        }
        counts
    }
}

struct CompletionFixture {
    _runtime: TestRuntimeRootGuard,
    db: TestPostgresDb,
    pool: PgPool,
    root: PathBuf,
}

impl CompletionFixture {
    async fn new() -> Self {
        let runtime = TestRuntimeRootGuard::new();
        Self::in_runtime(runtime).await
    }

    async fn in_runtime(runtime: TestRuntimeRootGuard) -> Self {
        let root = runtime.path().join("runtime");
        std::fs::create_dir_all(&root).unwrap();
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        Self {
            _runtime: runtime,
            db,
            pool,
            root,
        }
    }

    fn input(&self, channel: u64) -> Fixture {
        Fixture::at(self.root.join("injected_frames.json"), channel, true)
    }

    fn shared(&self, generation: u64) -> Arc<SharedData> {
        let mut shared = b2b_shared(Some(self.pool.clone()));
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = generation;
        shared
    }

    async fn restore(&self, shared: &Arc<SharedData>) {
        BootInputs::prepare(&self.root, 2)
            .unwrap()
            .restore(shared)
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

fn cleanup_complete(f: &Fixture) -> bool {
    f.history
        .try_native_settlement(NS, &f.ticket)
        .unwrap()
        .cleanup_complete
}

#[tokio::test]
async fn native_completion_retires_only_its_unconfirmed_placeholder() {
    use crate::services::discord::busy_followup_retry_store as retries;
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::services::discord::{shared_state::test_rest, status_panel_orphan_store as orphans};
    use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};

    let root = TestRuntimeRootGuard::new();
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
        let (key, actor) = b2b_active(&f, &shared).await;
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
        let prepared =
            NativePrepared::capture(&f.history, NS, f.ticket.clone(), key, Some(actor), &shared)
                .await
                .unwrap();
        let batch = b2b_batch(&f);
        let target = &f.ticket.source.as_ref().unwrap().target;
        prepared.any_key(&f.history).unwrap();
        let cleanup = prepared
            .admit(&batch, &batch, 0, target, &f.history, &shared)
            .await
            .unwrap();
        assert!(
            b2b_submit(&shared, cleanup.clone(), &f.history)
                .await
                .unwrap()
        );
        assert!(on_disk(channel).is_none() && cleanup_complete(&f));
        assert!(b2b_submit(&shared, cleanup, &f.history).await.unwrap());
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

async fn during_registry_lock<T>(path: &Path, action: impl Future<Output = T>) -> T {
    let held = Arc::new(AtomicBool::new(false));
    let result = RECORD_REGISTRY_LOCK
        .scope((path.to_path_buf(), held.clone()), action)
        .await;
    assert!(
        held.load(Ordering::SeqCst),
        "registry lock fixture ran at the record boundary"
    );
    result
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
        extra: serde_json::Map::from_iter([("native_proof".into(), json!(evidence))]),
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

#[tokio::test]
async fn native_8148_completion_records_only_its_own_run_once_pg() {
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
    let completions = settle_cases::queued_t2_clear(&fixture).await;
    fixture.close().await;
    assert_eq!(
        completions,
        [0, 1],
        "exact cancellation first, then completion first"
    );
}

#[tokio::test]
async fn native_claude_tool_offsets_persist_pg() {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use sha2::{Digest, Sha256};

    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let started_at = "2026-12-05T03:00:00.100Z";
    let prompt = |id, body, timestamp: Option<&str>| {
        json!({"type":"user","uuid":id,"sessionId":"native","timestamp":timestamp,
            "message":{"role":"user","content":body}})
    };
    let assistant = |id, block, timestamp: Option<&str>| {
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
    let close = json!({"type":"system","subtype":"turn_duration","sessionId":"native"});
    let cases = [
        (855601, "herdr", None, Some(started_at)),
        (855602, "tmux", Some(855600), Some(started_at)),
        (855603, "herdr", None, None),
    ];
    for (channel, host, parent, opener_time) in cases {
        let f = Fixture::at_target(
            fixture.root.join(format!("{channel}.json")),
            channel,
            true,
            json!({"host":host,"owner":"fixture-pane","root":"/tmp","execution_nonce":"incarnation-1"}),
        );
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
        }
        let source = f.ticket.source.as_ref().unwrap();
        let records = [
            prompt("before", "earlier prompt", Some("2026-12-05T02:59:00Z")),
            tool("earlier", Some("toolu_earlier"), Some(started_at)),
            close.clone(),
            prompt("own", "한국어 원본 입력", opener_time),
            tool("first", Some("toolu_first"), Some(started_at)),
            assistant(
                "agent-a",
                json!({"type":"tool_use","id":"toolu_agent_a","name":"Agent",
                "input":{"description":"first child"}}),
                Some("2026-12-05T03:00:00.300Z"),
            ),
            assistant(
                "agent-b",
                json!({"type":"tool_use","id":"toolu_agent_b","name":"Task",
                "input":{"description":"second child"}}),
                Some("2026-12-05T03:00:00.400Z"),
            ),
            json!({"type":"progress","sessionId":"native","parentToolUseID":"toolu_agent_a",
            "data":{"type":"agent_progress","agentId":"unrelated-child","message":{
                "type":"assistant","sessionId":"different-parent-session",
                "message":{"content":[{"type":"tool_use","id":"toolu_foreign_progress","name":"Read"}]}
            }}}),
            json!({"type":"user","sessionId":"native","timestamp":"2026-12-05T03:00:01.300Z",
            "sourceToolAssistantUUID":"agent-a","toolUseResult":{"agentId":"child-a","totalDurationMs":415,"totalTokens":23},
            "message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_agent_a","content":"done"},
                {"type":"tool_result","tool_use_id":"toolu_agent_b","content":"done",
                 "sourceToolAssistantUUID":"agent-b","toolUseResult":{"agentId":"child-b","isAsync":true,"totalDurationMs":20,"totalTokens":1}}
            ]}}),
            tool(
                "second",
                Some("toolu_second"),
                Some("2026-12-05T03:00:01.456Z"),
            ),
            tool("untimed", Some("toolu_untimed"), None),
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
        ];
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
                format!("{inside}\n{wrong_parent}\n{outside}\n"),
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
        let registrations = f.history.native_evidence_registrations_for_test().unwrap();
        let analysis = projection.unwrap().analyze(&registrations).unwrap();
        let [evidence] = analysis.evidence.as_slice() else {
            panic!("expected one verified run for {host} in {channel}: {analysis:?}");
        };
        let key = TurnKey::new(
            ChannelId::new(channel),
            row.user_msg_id,
            row.born_generation,
        )
        .with_episode_nonce(row.turn_nonce.as_deref());
        let settlement = durable(&f, evidence);
        record(&shared, &settlement, evidence, key, Some(&row), None).await;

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
            .filter(|event| event["kind"] == "tool_use");
        let actual: Vec<_> = tools
            .map(|event| {
                (
                    event.get("span_id").cloned(),
                    event.get("offset_ms").cloned(),
                    event.get("parent_span_id").cloned(),
                )
            })
            .collect();
        let expected = [
            (Some("toolu_first"), Some(0), None),
            (Some("toolu_agent_a"), Some(200), None),
            (Some("toolu_child_a"), Some(400), Some("toolu_agent_a")),
            (Some("toolu_agent_b"), Some(300), None),
            (Some("toolu_child_b"), Some(500), Some("toolu_agent_b")),
            (Some("toolu_second"), Some(1356), None),
            (Some("toolu_untimed"), None, None),
            (Some("toolu_reversed"), None, None),
            (None, Some(2000), None),
        ]
        .into_iter()
        .filter(|(id, _, _)| opener_time.is_some() || *id != Some("toolu_child_b"))
        .map(|(id, offset, parent)| {
            (
                id.map(|id| json!(id)),
                opener_time.and(offset).map(|ms| json!(ms)),
                parent.map(|id| json!(id)),
            )
        })
        .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{host} in {channel}: {events}");
        let rows = events.as_array().unwrap();
        let agent = rows
            .iter()
            .find(|e| e["span_id"] == "toolu_agent_a")
            .unwrap();
        assert_eq!(agent["exec_ms"], 415);
        assert_eq!(agent["tokens"], 23);
        assert!(
            rows.iter()
                .filter(|e| e["span_id"] != "toolu_agent_a")
                .all(|e| e.get("exec_ms").is_none() && e.get("tokens").is_none())
        );
        assert_eq!(
            rows.iter().find(|e| e["kind"] == "assistant").unwrap()["model"],
            "claude-sonnet"
        );
        assert_eq!(answer, "own answer");
        assert!(!events.to_string().contains("child-private-argument"));
    }
    fixture.close().await;
}

fn safety_refusal(prompt: &str, sidechain: bool) -> serde_json::Value {
    json!({
        "type": "system",
        "subtype": "model_refusal_no_fallback",
        "uuid": "stop",
        "sessionId": "native",
        "isSidechain": sidechain,
        "refusedUserMessageUuid": prompt,
    })
}

fn native_terminal_evidence(f: &Fixture, terminal: &serde_json::Value) -> Option<Evidence> {
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use sha2::{Digest, Sha256};

    let source = f.ticket.source.as_ref().unwrap();
    let prompt = json!({
        "type": "user",
        "uuid": "own",
        "sessionId": "native",
        "message": {"role": "user", "content": "한국어 원본 입력"},
    });
    let transcript = format!("{prompt}\n{terminal}\n");
    std::fs::write(&source.transcript, &transcript).unwrap();
    assert_eq!(
        f.history.receipt(
            NS,
            &f.ticket.key,
            (
                &source.transcript,
                0,
                "user",
                Some("own"),
                "한국어 원본 입력"
            ),
        ),
        Some(true),
    );
    let binding = SourceBinding {
        channel_id: f.ticket.channel_id,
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
    let mut evidence = projection
        .unwrap()
        .analyze(&f.history.native_evidence_registrations_for_test().unwrap())
        .unwrap()
        .evidence;
    assert!(evidence.len() <= 1);
    evidence.pop()
}

async fn await_classifier_remove(shared: &SharedData) {
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    await_within(
        async {
            while shared.turn_view_reconciler.ops().len() < 2 {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn native_classifier_stop_clears_only_the_owned_intake_hourglass() {
    use crate::services::discord::turn_view_reconciler::{
        TurnViewTarget, note_intake_turn_started_current,
    };
    use poise::serenity_prelude::{Http, MessageId};

    let runtime = TestRuntimeRootGuard::new();
    let http = Arc::new(Http::new("test-token"));
    let base = 1_400_000_000_000_008_748;
    let interrupt = json!({
        "type": "user", "sessionId": "native",
        "message": {"role":"user", "content":[{"type":"text", "text":"[Request interrupted by user]"}]},
    });
    let cases = [
        (safety_refusal("own", false), true, true),
        (safety_refusal("someone-else", false), false, false),
        (safety_refusal("own", true), false, false),
        (interrupt, true, false),
    ];
    for (i, (terminal, closes, clears)) in cases.into_iter().enumerate() {
        let f = Fixture::at(
            runtime
                .path()
                .join("runtime")
                .join(format!("classifier-{i}.json")),
            base + i as u64,
            true,
        );
        let shared = b2b_shared(None);
        let row = b2b_row(&f);
        let (key, actor) = b2b_active(&f, &shared).await;
        let message = MessageId::new(key.user_msg_id);
        let target = TurnViewTarget::intake_user_message(key.channel_id, message);
        assert!(
            note_intake_turn_started_current(
                &shared,
                &http,
                key.channel_id,
                message,
                "intake_test"
            )
            .await
        );

        let evidence = native_terminal_evidence(&f, &terminal);
        assert_eq!(evidence.is_some(), closes);
        if let Some(evidence) = evidence {
            assert_eq!(evidence.disposition, Disposition::Cancelled);
            let settlement = durable(&f, &evidence);
            let wrong_actor = CancelToken::new();
            record(
                &shared,
                &settlement,
                &evidence,
                key,
                Some(&row),
                Some(&wrong_actor),
            )
            .await;
            assert_eq!(shared.turn_view_reconciler.ops().len(), 1);
            for _ in 0..2 {
                record(
                    &shared,
                    &settlement,
                    &evidence,
                    key,
                    Some(&row),
                    Some(&actor),
                )
                .await;
            }
        }
        if clears {
            await_classifier_remove(&shared).await;
        }
        let ops: Vec<_> = shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .map(|op| {
                assert_eq!(op.target, target);
                (op.emoji, op.add)
            })
            .collect();
        let wanted = if clears {
            vec![('⏳', true), ('⏳', false)]
        } else {
            vec![('⏳', true)]
        };
        assert_eq!(ops, wanted);
    }
}

#[tokio::test]
async fn native_classifier_cleanup_retries_after_restart_but_never_clears_a_successor() {
    use crate::services::discord::turn_view_reconciler::{
        TurnViewDelivery, TurnViewReconciler, TurnViewTarget, note_intake_turn_started_current,
        sweep_orphan_tui_anchor_reactions,
    };
    use poise::serenity_prelude::{Http, MessageId};

    let runtime = TestRuntimeRootGuard::new();
    let http = Arc::new(Http::new("test-token"));
    for successor in [false, true] {
        let channel = 1_400_000_000_010_008_748 + u64::from(successor);
        let f = Fixture::at(
            runtime
                .path()
                .join("runtime")
                .join(format!("retry-{channel}.json")),
            channel,
            true,
        );
        let mut shared = b2b_shared(None);
        Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
            TurnViewReconciler::with_test_deliveries(vec![
                TurnViewDelivery::Delivered,
                TurnViewDelivery::Failed,
            ]);
        let row = b2b_row(&f);
        let (key, actor) = b2b_active(&f, &shared).await;
        let message = MessageId::new(key.user_msg_id);
        let target = TurnViewTarget::intake_user_message(key.channel_id, message);
        assert!(
            note_intake_turn_started_current(
                &shared,
                &http,
                key.channel_id,
                message,
                "intake_test"
            )
            .await
        );
        let evidence = native_terminal_evidence(&f, &safety_refusal("own", false)).unwrap();
        let settlement = durable(&f, &evidence);
        record(
            &shared,
            &settlement,
            &evidence,
            key,
            Some(&row),
            Some(&actor),
        )
        .await;
        await_classifier_remove(&shared).await;
        assert_eq!(shared.turn_view_reconciler.ops().len(), 2);
        std::fs::remove_file(inflight::inflight_state_path(
            &inflight::inflight_runtime_root().unwrap(),
            &ProviderKind::Claude,
            channel,
        ))
        .unwrap();

        let mut after = b2b_shared(None);
        Arc::get_mut(&mut after).unwrap().restart.current_generation = 2;
        if successor {
            assert!(
                note_intake_turn_started_current(
                    &after,
                    &http,
                    key.channel_id,
                    message,
                    "successor_test"
                )
                .await
            );
        }
        sweep_orphan_tui_anchor_reactions(&after, &ProviderKind::Claude).await;
        sweep_orphan_tui_anchor_reactions(&after, &ProviderKind::Claude).await;
        let ops: Vec<_> = after
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target == target && !op.add)
            .map(|op| op.emoji)
            .collect();
        assert_eq!(ops, if successor { vec![] } else { vec!['⏳'] });
    }
}

#[tokio::test]
async fn native_completion_keeps_the_input_checkmark_across_reconciliation_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::turn_view_reconciler::{
        note_intake_turn_cleared, note_intake_turn_completed, sweep_orphan_tui_anchor_reactions,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use std::collections::BTreeSet;

    let fixture = CompletionFixture::new().await;
    let f = fixture.input(1_430_000_000_000_008_487);
    let shared = fixture.shared(2);
    let mut row = b2b_row(&f);
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let _owned = force_channels(&[(row.channel_id, ClaudeTui)]);
    let target = settle_cases::queued_view(&fixture, &shared, &row);
    durable(
        &f,
        &proof(&f, Some("restored answer"), Disposition::Executed),
    );

    await_within(fixture.restore(&shared), WAIT_CAP).await;

    let cleared = on_disk(row.channel_id).is_none() && cleanup_complete(&f);
    let http = Arc::new(poise::serenity_prelude::Http::new("test-token"));
    for _ in 0..3 {
        await_within(
            sweep_orphan_tui_anchor_reactions(&shared, &ProviderKind::Claude),
            WAIT_CAP,
        )
        .await;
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

    let mut visible = BTreeSet::from(['⏳', '📬']);
    let mut checkmark_ops = Vec::new();
    for op in shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target == target)
    {
        if op.emoji == '✅' {
            checkmark_ops.push(op.add);
        }
        if op.add {
            visible.insert(op.emoji);
        } else {
            visible.remove(&op.emoji);
        }
    }
    let refusal = settle_cases::classifier_refusal(&fixture).await;
    fixture.close().await;
    assert_eq!(
        refusal,
        (1, 0),
        "classifier refusal must retire only the waiting view"
    );
    assert!(
        cleared,
        "the restored turn completed and released its inflight row"
    );
    assert_eq!(
        checkmark_ops,
        [true],
        "the completed input's checkmark flickered"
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
    let f = fixture.input(81480520);
    let shared = fixture.shared(2);
    let pool = &fixture.pool;
    let mut row = b2b_row(&f);
    let turn_id = turn(&row);
    row.terminal_delivery_committed = true;
    row.full_response = "wrong watcher outcome".into();
    row.user_text = "DISPATCH: unrelated native boot quote".into();
    inflight::save_inflight_state(&row).unwrap();
    let evidence = proof(&f, None, Disposition::Executed);
    f.history.note_native_any_key(NS, &f.ticket).unwrap();

    fixture.restore(&shared).await;
    let (kept, _) = receipt_settle::settle_boot(&shared, vec![row.clone()]).await;
    assert!(
        kept.is_empty(),
        "native row reached legacy restore dispatch inference"
    );
    assert!(on_disk(row.channel_id).is_some());
    let mut row = on_disk(row.channel_id).unwrap();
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
    let row = on_disk(row.channel_id).unwrap();
    assert!(row.terminal_receipt.is_some());
    let shared = fixture.shared(2);
    fixture.restore(&shared).await;
    let admitted =
        receipt_settle::settle_marked_row(&shared, &ProviderKind::Claude, row.channel_id).await;
    let (kept, _) = receipt_settle::settle_boot(&shared, vec![row.clone()]).await;
    assert!(
        kept.is_empty() && !admitted && on_disk(row.channel_id).is_some(),
        "watcher receipt retry deleted the native row"
    );
    let origins: Vec<String> =
        sqlx::query_scalar("SELECT consumed_origin_ids FROM turns WHERE turn_id = $1")
            .bind(&turn_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(origins, row.input_origin_ids);

    durable(&f, &evidence);
    fixture.restore(&shared).await;
    fixture.restore(&shared).await;
    assert_eq!(transcript(pool, &turn_id).await, None);
    assert!(cleanup_complete(&f));
    fixture.close().await;
}

#[tokio::test]
async fn native_8148_fix1_boot_dynamic_channel_transcript_pg() {
    use crate::logging::pg_census::test_access::{acquire_census, census_pool};

    let fixture = CompletionFixture::new().await;
    let measured = census_pool(&fixture.db.database_url, 4).await;
    let mut shared = b2b_shared(Some(measured.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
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
        let f = fixture.input(81480530 + index as u64);
        let mut row = b2b_row(&f);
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
        durable(
            &f,
            &proof(&f, Some("restored answer"), Disposition::Executed),
        );
        if case == "alias" {
            let _capture = tracing::dispatcher::set_default(&dispatch);
            during_registry_lock(
                &fixture.root.join("injected_frames.json"),
                fixture.restore(&shared),
            )
            .await;
        } else {
            fixture.restore(&shared).await;
        }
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

#[test]
fn native_completion_logs_delayed_actor_ack_with_stage_timings() {
    use crate::logging::tests::capture_logs_with_default_filter;
    use crate::services::discord::turn_finalizer::{
        actor_state::FinalizeMsg, test_support::manual_inbox,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let logs = capture_logs_with_default_filter(|| {
        runtime.block_on(async {
            let root = TestRuntimeRootGuard::new();
            let f = Fixture::at(
                root.path().join("runtime/injected_frames.json"),
                81480536,
                true,
            );
            let shared = b2b_shared(None);
            let (key, actor) = b2b_active(&f, &shared).await;
            b2b_row(&f);
            let prepared = NativePrepared::capture(
                &f.history,
                NS,
                f.ticket.clone(),
                key,
                Some(actor),
                &shared,
            )
            .await
            .unwrap();
            prepared.any_key(&f.history).unwrap();
            let batch = b2b_batch(&f);
            let target = &f.ticket.source.as_ref().unwrap().target;
            let work = prepared
                .admit(&batch, &batch, 0, target, &f.history, &shared)
                .await
                .unwrap();
            let (finalizer, mut inbox) = manual_inbox();
            let actor = shared.turn_finalizer.tx.clone();
            tokio::time::pause();
            let (result, ()) = tokio::join!(
                await_within(
                    finalizer.submit_native(work, f.history.clone(), shared),
                    WAIT_CAP
                ),
                async {
                    let Some(msg @ FinalizeMsg::Native { .. }) =
                        await_within(inbox.recv(), WAIT_CAP).await
                    else {
                        panic!("expected native cleanup request");
                    };
                    tokio::time::advance(Duration::from_secs(5)).await;
                    assert!(actor.send(msg).is_ok());
                },
            );
            assert!(result.unwrap());
            assert!(cleanup_complete(&f) && on_disk(key.channel_id.get()).is_none());
        });
    });
    let event = logs
        .lines()
        .find(|line| line.contains("[native] turn completion delayed"))
        .unwrap_or_else(|| panic!("missing delayed native completion event: {logs}"));
    for (field, expected) in [("prepare_ms", 0), ("records_ms", 0), ("cleanup_ms", 5_000)] {
        let field = format!("{field}={expected}");
        assert!(
            event.split_whitespace().any(|part| part == field),
            "{event}"
        );
    }
}

#[tokio::test]
async fn native_8148_fix1_live_record_survives_registry_contention_pg() {
    let fixture = CompletionFixture::new().await;
    let f = fixture.input(81480535);
    let shared = fixture.shared(1);
    let (key, actor) = b2b_active(&f, &shared).await;
    let row = b2b_row(&f);
    inflight::save_inflight_state(&row).unwrap();
    let prepared =
        NativePrepared::capture(&f.history, NS, f.ticket.clone(), key, Some(actor), &shared)
            .await
            .unwrap();
    let batch = b2b_batch(&f);
    prepared.any_key(&f.history).unwrap();
    let target = &f.ticket.source.as_ref().unwrap().target;
    let work = prepared
        .admit(&batch, &batch, 0, target, &f.history, &shared)
        .await
        .unwrap();
    assert!(
        during_registry_lock(
            &fixture.root.join("injected_frames.json"),
            b2b_submit(&shared, work, &f.history)
        )
        .await
        .unwrap()
    );
    assert!(cleanup_complete(&f) && on_disk(row.channel_id).is_none());
    fixture.close().await;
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
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let fixture = CompletionFixture::new().await;
        let (pool, shared) = (&fixture.pool, fixture.shared(1));
        let cases = ["after-clear", "fresh", "boot", "cleared", "clear-boundary", "rotated", "foreign"];
        for (index, case) in cases.into_iter().enumerate() {
            let channel_id = 82610500 + index as u64;
            let after_clear = case == "after-clear";
            let message_id = if after_clear {
                record_recent_context_boundary(Some(pool), &channel_id.to_string(), &CLEARED).await.unwrap();
                let millis = chrono::Utc::now().timestamp_millis() + 1 - 1_420_070_400_000;
                (millis as u64) << 22
            } else {
                channel_id + 1
            };
            let f = Fixture::at_message(
                fixture.root.join(format!("{case}.json")),
                channel_id,
                message_id,
                true,
                json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
            );
            let mut row = b2b_row(&f);
            let (channel, key) = (ChannelId::new(row.channel_id), format!("fixture-host:{case}"));
            let run = f.ticket.source.as_ref().unwrap().session_id.clone();
            let owner = row.channel_id + if case == "foreign" { 500 } else { 0 };
            sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3)")
                .bind(&key).bind(&shared.token_hash).bind(owner.to_string()).execute(pool).await.unwrap();
            row.session_key = Some(key.clone());
            row.tmux_session_name = Some(format!("pane-{case}"));
            inflight::save_inflight_state(&row).unwrap();
            if case != "boot" {
                crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, case).await;
                shared.core.lock().await.sessions.get_mut(&channel).unwrap().cleared = case == "cleared";
            }
            if case == "clear-boundary" {
                record_recent_context_boundary(Some(pool), &row.channel_id.to_string(), &CLEARED).await.unwrap();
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
            if after_clear {
                use crate::services::discord::turn_finalizer::terminal_handler::native_supply::{
                    native_completion::hook_tests::HOLD_SETTLEMENT_LOCK, port,
                };
                use crate::services::tui_o::{shadow::SourceRange, writer::input_notices::NoticeOrigin};
                use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

                let (key, actor) = b2b_active(&f, &shared).await;
                supply_register(&f, &shared, key, Some(actor)).await;
                let mut batch = b2b_batch(&f);
                batch.generation = key.generation;
                batch.binding_seq = 1;
                let origin = NoticeOrigin {
                    record: SourceRange { source: batch.binding.source.clone(), start: 0, end: batch.through },
                    logical_session: "fixture-pane".into(),
                    binding_seq: batch.binding_seq,
                    execution_nonce: "incarnation-1".into(),
                };
                let capture = SupplyCapture::new(&f, &fixture.root.join("after-clear-store"), true);
                let port = port(channel_id, shared.clone(), capture.bindings);
                let lock_path = fixture.root.join("after-clear.lock");
                let open_lock = || {
                    std::fs::OpenOptions::new().read(true).write(true).open(&lock_path).unwrap()
                };
                let lock = open_lock();
                let first = HOLD_SETTLEMENT_LOCK
                    .scope(lock.try_clone().unwrap(), await_within(
                        port.inner.offer(batch.clone(), batch, 0, origin), WAIT_CAP,
                    ))
                    .await;
                lock.unlock().unwrap();
                assert_eq!(first, Err("native control history busy".into()));
                let revision = f.history.native_classification_revision().unwrap();
                HOLD_SETTLEMENT_LOCK
                    .scope(lock.try_clone().unwrap(), await_within(port.inner.retry(), WAIT_CAP))
                    .await;
                assert!(matches!(open_lock().try_lock(), Err(std::fs::TryLockError::WouldBlock)));
                lock.unlock().unwrap();
                assert_eq!(f.history.native_classification_revision().unwrap(), revision);
                assert!(!cleanup_complete(&f));
                assert!(on_disk(channel_id).is_some());
                poll_within(async || {
                    port.inner.retry().await;
                    cleanup_complete(&f).then_some(()).ok_or_else(|| "AFTER_CLEAR cleanup pending".into())
                }, Duration::from_secs(3), "retry AFTER_CLEAR at the same revision").await.unwrap();
                let saved = f.history.native_settlement(NS, &f.ticket).unwrap();
                assert!(saved.cleanup_complete);
                assert_eq!(saved.outcome.unwrap().disposition, Disposition::Executed);
            } else {
                let evidence = proof(&f, Some("own answer"), Disposition::Executed);
                let settlement = durable(&f, &evidence);
                let turn = TurnKey::new(channel, row.user_msg_id, row.born_generation)
                    .with_episode_nonce(row.turn_nonce.as_deref());
                record(&shared, &settlement, &evidence, turn, Some(&row), None).await;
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
