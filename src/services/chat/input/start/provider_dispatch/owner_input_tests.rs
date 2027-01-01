use super::super::StreamingTurn;
use super::*;
use crate::domain::provider::ProviderKind;
use crate::services::chat::queue::input_owner::admission::{AdmissionTicket, admit};
use crate::services::chat::queue::input_owner::drive::claim_turn;
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;
use std::time::Duration;

const PROMPT: &str = "owner busy question";
const AUTHOR: &str = "7";
const NAME: &str = "tester";

fn synthetic_id(channel: u64) -> u64 {
    channel + 6_000_000_000_000_000_000
}

#[test]
fn hosted_cold_start_preserves_no_key_proof_through_owned_launch_and_settlement() {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::chat::queue::input_owner::ingress::Hold;
    use crate::services::claude_tui::{guarded_outcome::SubmissionError, input::PreparationHold};
    use crate::services::hosted_launch::HostedLaunchEndpoint;
    use crate::services::provider::{
        cancel_token_claude_interrupt::HostedSubmission, hosted_before_start,
    };
    use crate::services::turn_host::HostedTurnPlan;
    use crate::services::turn_orchestrator::pending_queue_file_path;

    let root = crate::config::runtime_root().unwrap();
    let _binding_root =
        crate::services::chat::finish::native_prepare::BindingRoot::enter(Some(&root));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .unwrap();
    let entered = runtime.enter();
    let provider = ProviderKind::Claude;
    let shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
    let host = TurnHost::Hosted(Box::new(HostedTurnPlan {
        host: crate::services::session_host::HostKind::HerdrCore,
        endpoint: HostedLaunchEndpoint {
            execution_node: "fixture".into(),
            config_key: "fixture".into(),
            socket_addr: "fixture.sock".into(),
            session_name: "fixture".into(),
        },
        row: None,
        bootstrap: false,
    }));

    for (channel, reserved) in [(7_272_651, false), (7_272_652, true)] {
        let (attempt, _, _) = native_input::tests::cold_attempt(&root, channel);
        let name = attempt["target"]["owner"].as_str().unwrap().to_owned();
        let id = ChannelId::new(channel);
        let mailbox = shared.mailbox(id);
        let message_id = synthetic_id(channel);
        let original = serde_json::from_value(json!({
            "author_id": 7, "channel_id": channel, "message_id": message_id, "text": PROMPT,
            "queued_generation": 1, "source_message_ids": [message_id]
        }))
        .unwrap();
        let (front, claim) = runtime.block_on(async {
            let path = pending_queue_file_path(&provider, &shared.token_hash, id).unwrap();
            mailbox
                .v2_adopt(path, format!("claude/{}", shared.token_hash))
                .await
                .unwrap();
            mailbox
                .v2_admit_ticket(original, name.clone())
                .await
                .unwrap();
            let front = mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert!(owner.grant_front(&front)?);
                    Ok(front)
                })
                .await
                .unwrap();
            let claim = claim_turn(&mailbox, message_id, &front)
                .await
                .unwrap()
                .unwrap();
            (front, claim)
        });
        let mut owner = Registration::observed(
            mailbox.clone(),
            ("claude", InputOrigin::Discord, false),
            (&host, None),
            &front.1,
        )
        .unwrap();
        owner.native = Some(native_input::tests::owned_for_test(&shared, &claim));
        let turn =
            StreamingTurn::test_fixture(None, &provider, &host, channel, Some(&name), PROMPT);
        let state = turn.cancel.prepare_hosted_interrupt(
            provider.clone(),
            &HostedOwner {
                provider: "claude".into(),
                discord_token_hash: shared.token_hash.clone(),
                channel_id: channel.to_string(),
                logical_key: name.clone(),
                owner_node: "fixture".into(),
                runtime_root: "/fixture".into(),
            },
        );
        let (settled, mut answer) = tokio::sync::oneshot::channel();
        let result = execute_front(
            turn,
            std::sync::mpsc::channel().0,
            claim,
            owner,
            settled,
            |turn, _| {
                let hook = scope::launch_hook().expect("the cold route handed its launch over");
                if !reserved {
                    return Err("opaque launch error before reserve".into());
                }
                let (target, source) = (attempt["target"].clone(), attempt["source"].clone());
                let logical = name.clone();
                let submit = Box::new(move |frame: String| {
                    assert_eq!(frame, PROMPT);
                    let mut input = state.submission.lock().unwrap();
                    assert!(state.prepare_input(&mut input));
                    state.finish_input(&mut input, HostedSubmission::Unsubmitted, true);
                    scope::vetoed("no start signal, with no key sent");
                    let hold = PreparationHold::before_for_test(
                        &logical,
                        "hosted_composer_not_ready",
                        "no start signal".into(),
                    );
                    Err(SubmissionError::Held(hold))
                });
                let result = hook(
                    scope::Lineage::Created,
                    target,
                    source,
                    Some("fixture.sock#pane".into()),
                    submit,
                );
                assert!(hosted_before_start::ended_untouched(&turn.cancel));
                assert_eq!(
                    answer.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                );
                result
            },
        );
        assert_eq!(answer.try_recv().unwrap(), result);
        let error = result.as_ref().unwrap_err();
        assert!(error.proof().surely_unsent());
        if reserved {
            assert_eq!(Hold::from_refusal(error.proof()), Some(Hold::ScreenMissing));
            runtime.block_on(held_effects::settle(
                (&shared, &provider),
                &mailbox,
                channel,
                &front,
                &result,
            ));
            assert_eq!(held_effects::spy::seen(channel), (0, 1));
        } else {
            assert_eq!(error.as_str(), "NotSent(\"owner_start_failed\")");
        }
    }
    drop(entered);
}

#[tokio::test]
async fn switched_input_waits_past_the_cap_for_the_previous_ai_pg() {
    use crate::db::agents::{channel_ai, finish_switch};
    use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
    use crate::services::turn_orchestrator::test_support::queue_item;
    use ProviderKind::{Claude, Codex};

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    let channel = 100_000_012_551_293;
    let _on = scope::force_pre_key_hold_for_test(channel);
    let _writer = crate::services::tui_o::writer::host::process_readiness().claim_for_test(channel);
    channel_ai(&pool, channel, channel, &Codex, Some(&Claude))
        .await
        .unwrap();
    let mailbox = shared.mailbox(ChannelId::new(channel));
    let path = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("claude/switched/{channel}.json"));
    mailbox.v2_adopt(path, "switched".into()).await.unwrap();
    let item = queue_item(channel, channel + 1, 7, 1, PROMPT);
    admit(&mailbox, &item, AdmissionTicket::new()).await;
    let drive = owner_drive(
        (mailbox.clone(), Some(pool.clone())),
        (Claude, channel),
        Arc::new(|_| panic!("previous AI still answering")),
        Some(shared.clone()),
    );
    let grant = || grant_stalled_for_tests(mailbox.clone(), channel);
    let result = (drive.handoff)(grant().await.unwrap()).await;
    let later = chrono::Utc::now().timestamp_millis() as u64 + 601_000;
    let kept = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.tick(later)?;
            Ok(owner.front().map(|front| front.1.message_id))
        })
        .await
        .unwrap();
    assert_eq!(kept, Some(item.message_id));
    assert_eq!(
        result.unwrap_err().proof(),
        Refusal::BeforeKey(Cause::TurnRunning)
    );
    assert!(!shared.ready_for_input(ChannelId::new(channel), true).await);
    finish_switch(&pool, channel, &Codex, &Claude)
        .await
        .unwrap();
    assert!(shared.ready_for_input(ChannelId::new(channel), true).await);
    let (_, next) = grant().await.unwrap();
    assert_eq!(next.message_id, item.message_id);
    assert_eq!(next.text, PROMPT);
    assert!(grant().await.is_none());
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_start_held_behind_a_waiting_writer_is_kept_unsent_at_the_cap() {
    use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
    use crate::services::chat::queue::input_owner::drive::{test_clock, wake};
    use crate::services::codex_tui::canary::CANARY_CHANNEL;
    use crate::services::tui_o::{cutover::test_override, ownership};
    use crate::services::turn_host::{HeldLook, held_look};
    const START: u64 = 1_800_000_000_000;
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let channel = CANARY_CHANNEL;
    let channels = serde_json::to_string(&[(channel, CodexTui)]).unwrap();
    let _selection = root.set_value(test_override::CHANNELS_ENV, &channels);
    let _host = crate::config::session_hosts::force_for_test(Some("local"), &[(channel, "local")])
        .with_screen();
    let gate = ownership::gate("codex");
    gate.acquired();
    assert!(matches!(
        held_look(None, &ProviderKind::Codex, channel, None).await,
        HeldLook::Wait
    ));
    let _on = scope::force_pre_key_hold_for_test(channel);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(ChannelId::new(channel));
    let path = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("codex/held-start/{channel}.json"));
    mailbox.v2_adopt(path, "held-start".into()).await.unwrap();
    let message = synthetic_id(channel);
    let original = serde_json::from_value(json!({
        "author_id": 7, "channel_id": channel, "message_id": message, "text": PROMPT,
        "queued_generation": 1, "source_message_ids": [message]
    }))
    .unwrap();
    admit(&mailbox, &original, AdmissionTicket::new()).await;
    test_clock::pin(channel, START);
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let _capture = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log.reopen().unwrap())
            .finish(),
    );
    wake(owner_drive(
        (mailbox.clone(), None),
        (ProviderKind::Codex, channel),
        Arc::new(|_| panic!("must not start without a writer")),
        None,
    ));
    let kept = || mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
    tokio::time::sleep(Duration::from_secs(599)).await;
    let waiting = kept().await.unwrap();
    assert_eq!(waiting["items"][0]["text"], PROMPT, "{waiting}");
    let logs = fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        logs.lines()
            .filter(
                |line| line.contains("WARN") && line.contains("owner front held for 120 seconds")
            )
            .count(),
        1,
        "{logs}"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    let capped = kept().await.unwrap();
    assert_eq!(capped["items"], json!([]), "{capped}");
    let retained = &capped["retained_inputs"][0];
    assert_eq!(retained["disposition"], "known_not_sent", "{capped}");
    gate.lost();
}

#[tokio::test]
async fn retained_host_refusal_clears_only_its_queued_generation() {
    use crate::domain::ids::MessageId;
    use crate::services::chat::marks as view;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::chat::queue::input_owner::admission::Admission;
    use crate::services::turn_host::HostedRefusal;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::HttpBuilder;

    struct WakeGuard(ChannelId);
    impl Drop for WakeGuard {
        fn drop(&mut self) {
            let _ = set_owner_wake_for_tests(self.0, None);
        }
    }

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    for (offset, newer) in [false, true].into_iter().enumerate() {
        let channel = ChannelId::new(100_000_009_785_101 + offset as u64 * 10);
        let original_id = channel.get() + 1;
        let waiting_id = channel.get() + 2;
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let http = Arc::new(
            HttpBuilder::new("fixture-token")
                .proxy("http://127.0.0.1:0")
                .ratelimiter_disabled(true)
                .build(),
        );
        shared.turn_view_reconciler.record_test_reactions(
            crate::services::chat::outbound::bot_http::test_outbound(http.clone()),
        );
        let mailbox = shared.mailbox(channel);
        let path = crate::services::chat::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join(format!("claude/retained-marker/{channel}.json"));
        mailbox
            .v2_adopt(path, format!("retained-marker-{offset}"))
            .await
            .unwrap();
        for (message_id, text) in [(original_id, PROMPT), (waiting_id, "another original")] {
            let item: PendingQueueItem = serde_json::from_value(json!({
                "author_id": 7, "channel_id": channel.get(), "message_id": message_id,
                "queued_generation": 1, "source_message_ids": [message_id],
                "merge_consecutive": false, "text": text
            }))
            .unwrap();
            assert!(matches!(
                admit(&mailbox, &item, AdmissionTicket::new()).await,
                Admission::Accepted(_)
            ));
        }
        let front = mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                let front = owner.front().unwrap();
                assert!(owner.grant_front(&front)?);
                Ok(front)
            })
            .await
            .unwrap();
        assert_eq!(front.1.message_id, original_id);
        let claim = claim_turn(&mailbox, original_id, &front)
            .await
            .unwrap()
            .unwrap();
        assert!(claim.followers().is_empty());

        for (message, generation) in [(original_id, 1), (waiting_id, 1)]
            .into_iter()
            .chain(newer.then_some((original_id, 2)))
        {
            assert!(
                view::note_intake_queue_marker_added(
                    &shared,
                    channel,
                    MessageId::new(message),
                    generation,
                    '📬',
                    "test_retained_marker"
                )
                .await
            );
        }
        let persisted = |message| {
            crate::services::chat::runtime_store::discord_turn_view_reconciler_root()
                .unwrap()
                .join("intake_user_message")
                .join(format!("{}-{message}.json", channel.get()))
        };
        let saved_generation = |message| {
            let value: Value =
                serde_json::from_slice(&fs::read(persisted(message)).unwrap()).unwrap();
            value["owner_generation"].as_u64().unwrap()
        };
        assert_eq!(saved_generation(original_id), if newer { 2 } else { 1 });
        assert_eq!(saved_generation(waiting_id), 1);
        let before = shared.turn_view_reconciler.ops().len();
        let woke = Arc::new(tokio::sync::Notify::new());
        let wake = woke.clone();
        assert!(
            set_owner_wake_for_tests(channel, Some(Arc::new(move || wake.notify_one()))).is_none()
        );
        let _wake = WakeGuard(channel);
        let refusal = HostedRefusal::EndpointNotLocal {
            node: "fixture".into(),
        };
        let kind = super::super::start_failure::confirmed(&refusal).unwrap();
        let failure = super::super::start_failure::Failure::claimed(&mailbox, &claim);
        assert_eq!(
            failure
                .commit(
                    kind,
                    refusal.to_string(),
                    Some(shared.clone()),
                    channel,
                    None
                )
                .await
                .unwrap(),
            Some(true)
        );
        await_within(woke.notified(), WAIT_CAP).await;
        let state = mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(
            state["retained_inputs"].as_array().unwrap().len(),
            1,
            "{state}"
        );
        assert_eq!(
            state["retained_inputs"][0]["input"]["original"]["message_id"],
            original_id
        );
        assert_eq!(
            state["retained_inputs"][0]["input"]["original"]["queued_generation"],
            1
        );
        assert_eq!(state["items"].as_array().unwrap().len(), 1, "{state}");
        assert_eq!(state["items"][0]["message_id"], waiting_id);
        let ops = shared.turn_view_reconciler.ops();
        let present = |message| {
            ops.iter()
                .filter(|op| {
                    op.target.channel_id == channel
                        && op.target.message_id.get() == message
                        && op.emoji == '📬'
                })
                .fold(false, |_, op| op.add)
        };
        assert!(present(waiting_id));
        assert_eq!(
            present(original_id),
            newer,
            "only the retained source generation is cleared"
        );
        let removed: Vec<_> = ops[before..]
            .iter()
            .filter(|op| op.target.channel_id == channel && !op.add && op.emoji == '📬')
            .map(|op| op.target.message_id.get())
            .collect();
        assert_eq!(removed, if newer { vec![] } else { vec![original_id] });
        assert_eq!(persisted(original_id).exists(), newer);
        if newer {
            assert_eq!(saved_generation(original_id), 2);
        }
        assert_eq!(saved_generation(waiting_id), 1);
    }
}

#[path = "owner_input_idle_tests.rs"]
pub(super) mod idle;

#[path = "owner_input_stop_gate_tests.rs"]
mod stop_gate;
