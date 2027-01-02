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

#[test]
fn synthetic_inputs_see_a_turn_that_survived_restart_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedState, test_support as hosted_test_support,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::chat::input::test_fixture::StoredRuntime;
    use crate::services::chat::queue::input_owner::admission::{self, Admission};
    use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
    use crate::services::chat::queue::input_owner::routine::synthetic_original;
    use crate::services::hosted_admission::{
        Admission as HostedAdmission, force_for_test as force_hosted_admission,
    };
    use crate::services::session_host::{
        HostKind, registry::session_core_rig_tests::FakeCore, session_temp_path,
    };
    use crate::services::tui_o::cutover::test_override;
    use crate::services::tui_prompt_dedupe::{
        self as dedupe, binding_context::PreparedIncarnation, binding_events,
    };
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptId, Command, Frame, FrameHash, SettlementEvent, Ticket,
    };
    use crate::services::turn_orchestrator::restart_operation::Operation;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const CHANNEL: u64 = 100_000_012_551_346;
    const NODE: &str = "mac-mini";
    const SESSION_ID: &str = "01a11d6a-8e58-75f0-ba6b-1e25fbb4ff0d";

    struct Cleanup(u64);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            binding_events::forget_channel_for_tests(self.0);
            dedupe::reset_state_for_tests();
        }
    }

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let runtime_root = crate::config::runtime_root().unwrap();
    let root = runtime_root.canonicalize().unwrap();
    let _binding_root =
        crate::services::chat::finish::native_prepare::BindingRoot::enter(Some(&root));
    let _cleanup = Cleanup(CHANNEL);
    dedupe::reset_state_for_tests();
    assert_ne!(
        crate::services::chat::runtime_store::allocate_process_generation(),
        0
    );

    let channel = ChannelId::new(CHANNEL);
    let channel_text = CHANNEL.to_string();
    let channels = serde_json::to_string(&[(CHANNEL, RuntimeHandoffKind::CodexTui)]).unwrap();
    let _selection = _root.set_value(test_override::CHANNELS_ENV, &channels);
    let _writer = crate::services::tui_o::writer::host::process_readiness().claim_for_test(CHANNEL);
    let _screen = crate::config::session_hosts::screen_test_support::Screen::both(CHANNEL);
    let (o_store, o_era) =
        crate::services::hosted_launch::o_store_for_test(&runtime_root, &[CHANNEL]);
    o_store
        .open_channel(&o_era, CHANNEL)
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(0)
        .unwrap();
    let _writer_accepts = crate::services::hosted_launch::force_writer_accepts(Some(true));

    let logical = format!("AgentDesk-codex-survived-restart-{CHANNEL}");
    let launch =
        PreparedIncarnation::prepare("codex", &logical, Some(CHANNEL), None, false).unwrap();
    crate::services::tmux_common::spawn_markers::stamp_spawn_markers(&logical, Some(&launch))
        .unwrap();

    let core = FakeCore::start(HostKind::HerdrCore);
    let mut owner = hosted_test_support::owner(&channel_text);
    owner.provider = "codex".into();
    owner.owner_node = NODE.into();
    owner.logical_key = logical.clone();
    owner.runtime_root = runtime_root.display().to_string();
    let mut record =
        hosted_test_support::record(&owner, &launch.context.execution_nonce, HostedState::Bound);
    record.source_ref.provider = "codex".into();
    record.source_ref.channel = channel_text.clone();
    record.source_ref.logical_key = logical.clone();
    record.source_ref.runtime_root = owner.runtime_root.clone();
    record.expected.as_mut().unwrap().binding_provider = "codex".into();
    let _hosts = core.take_over(&mut record, &[]);
    core.world().sessions[0].report("working");
    fs::write(
        session_temp_path(&logical, "host_kind"),
        core.kind().as_str(),
    )
    .unwrap();

    let fixture_path = Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests/fixtures/codex_busy_inject/model_turn.jsonl");
    let rollout = root.join("rollout.jsonl");
    let records: String = fs::read_to_string(&fixture_path)
        .unwrap()
        .lines()
        .take(11)
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(&rollout, records).unwrap();
    dedupe::register_tmux_channel(&logical, CHANNEL);
    crate::services::codex_tui::session::install_codex_tui_runtime_binding(
        &logical,
        Some(0),
        dedupe::TuiRuntimeBinding::codex(&rollout, Some(SESSION_ID.into()), 0, (None, None)),
    );
    dedupe::admit_hosted_execution(&logical, &record.execution_nonce);

    let install_hosts = core.thread_installer((NODE, &channel_text, &ProviderKind::Codex), &[]);
    let stop_file = root.join("absent-admission-stop");
    let thread_root = root.clone();
    let _admission = force_hosted_admission(HostedAdmission::new(true, Some(stop_file.clone())));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .on_thread_start(move || {
            install_hosts();
            binding_events::set_test_root(Some(&thread_root));
            std::mem::forget(crate::services::hosted_launch::force_writer_accepts(Some(
                true,
            )));
            std::mem::forget(force_hosted_admission(HostedAdmission::new(
                true,
                Some(stop_file.clone()),
            )));
        })
        .build()
        .unwrap();

    runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
        record.owner.discord_token_hash = shared.token_hash.clone();
        let key = format!("codex/{}/{NODE}:{logical}", shared.token_hash);
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3, $4)",
        )
        .bind(&key)
        .bind(&shared.token_hash)
        .bind(&channel_text)
        .bind(serde_json::to_value(&record).unwrap())
        .execute(&pool)
        .await
        .unwrap();

        let stored = StoredRuntime::at(&root);
        stored.attach(&shared);
        {
            let owners = shared.restart.native_channel_owners.get().unwrap();
            let native_owner = owners.channel(CHANNEL).await.unwrap();
            let mut store = native_owner.lock().await;
            let attempt = AttemptId {
                namespace: format!("codex/{}", shared.token_hash),
                key: "pre-restart".into(),
            };
            let attribution = serde_json::from_value(json!({
                "key": {
                    "identity": {
                        "primary": 7,
                        "queued_generation": 1,
                        "sources": [{"message_id": 7, "queued_generation": 1}]
                    },
                    "attempt": {
                        "nonce": "pre-restart",
                        "provider": "codex",
                        "source": {"kind": "pre_source"},
                        "target": {
                            "host": "herdr_core",
                            "owner": record.owner.logical_key,
                            "root": record.location.as_ref().unwrap().socket_addr,
                            "execution_nonce": record.execution_nonce
                        }
                    }
                },
                "owning_episode": {
                    "user_message_id": 7,
                    "turn_nonce": "pre-restart",
                    "generation": 1
                }
            }))
            .unwrap();
            for event in [
                SettlementEvent::Plan {
                    attempt: attempt.clone(),
                    ticket: Ticket {
                        input: 7,
                        generation: 1,
                    },
                    frame: Frame {
                        hash: FrameHash::Sha256([1; 32]),
                        offset: 0,
                    },
                    attribution: Some(attribution),
                },
                SettlementEvent::Attempt {
                    attempt,
                    command: Command::MarkKeyed,
                },
            ] {
                let epoch = store.settlement().epoch();
                store.apply(epoch, event).unwrap();
                store.wait_commit().unwrap();
            }
        }

        let restarted = stored.restart(shared).await;
        restarted
            .http
            .cached_bot_token
            .set("survived-restart-test".into())
            .unwrap();
        let mailbox = restarted.mailbox(channel);
        assert!(mailbox.cancel_token().await.unwrap().is_none());
        let queue_path = crate::services::chat::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join(format!("codex/survived-restart/{CHANNEL}.json"));
        mailbox
            .v2_adopt(queue_path, format!("codex/{}", restarted.token_hash))
            .await
            .unwrap();
        assert!(!uses_relay(&ProviderKind::Codex, CHANNEL));
        assert!(crate::services::tui_o::cutover::owns_output(CHANNEL));
        assert!(crate::services::hosted_launch::o_writer_ready(
            CHANNEL,
            RuntimeHandoffKind::CodexTui
        ));
        assert!(
            !crate::services::chat::recovery::session_reader::first_input_waits(
                &restarted,
                &ProviderKind::Codex,
                channel
            )
            .await,
            "fixture must not wait on first_input"
        );
        assert!(
            matches!(
                crate::services::turn_host::for_turn(
                    Some(&pool),
                    &ProviderKind::Codex,
                    CHANNEL,
                    Some(&key)
                )
                .await,
                TurnHost::Hosted(_)
            ),
            "fixture turn_host must resolve to Hosted"
        );
        let mut active = None;
        assert!(
            busy_source::survived_restart(
                Some(&restarted),
                &ProviderKind::Codex,
                CHANNEL,
                &mut active
            )
            .await
            .is_some(),
            "fixture must observe the pre-restart running turn"
        );
        assert_eq!(active, Some(7));

        let idle_calls = Arc::new(AtomicUsize::new(0));
        let calls = idle_calls.clone();
        let idle_mailbox = mailbox.clone();
        let idle: Handoff = Arc::new(move |front| {
            calls.fetch_add(1, Ordering::SeqCst);
            let mailbox = idle_mailbox.clone();
            Box::pin(async move {
                let claim = claim_turn(&mailbox, front.1.message_id, &front)
                    .await?
                    .ok_or_else(|| Failure::before_key("front_not_granted"))?;
                mailbox
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().ok_or("V2 not adopted")?;
                        Ok(owner.complete_claimed_locally(
                            (claim.front(), claim.number()),
                            claim.followers().len(),
                        ))
                    })
                    .await?
                    .map_err(Failure::from)
            })
        });
        let drive = owner_drive(
            (mailbox.clone(), Some(pool.clone())),
            (ProviderKind::Codex, CHANNEL),
            idle,
            Some(restarted.clone()),
        );

        let routine_msg = CHANNEL + 101;
        let routine_turn = format!("discord:{CHANNEL}:{routine_msg}");
        let (routine_item, routine_ticket) =
            synthetic_original(&routine_turn, CHANNEL, "routine follow-up", 1).unwrap();
        let routine_ctx = json!({
            "origin": "routine",
            "source": "routine-runtime",
            "turn_id": routine_turn,
            "request_owner": 1,
            "request_owner_name": "routine-runtime",
            "metadata": {"routine_id": "r-join"}
        });
        assert!(matches!(
            admission::admit_with_context(&mailbox, &routine_item, routine_ticket, routine_ctx)
                .await,
            Admission::Accepted(_)
        ));
        let front = grant_stalled_for_tests(mailbox.clone(), CHANNEL)
            .await
            .unwrap();
        let joined = (drive.handoff)(front).await;
        assert_eq!(joined, Ok(()));
        assert_eq!(idle_calls.load(Ordering::SeqCst), 0);
        assert!(
            core.world().sessions[0]
                .typed
                .iter()
                .any(|text| text.contains("routine follow-up")),
            "{:?}",
            core.world().sessions[0].typed
        );

        let op = Operation::new("codex", &restarted.token_hash, CHANNEL, "message:1").unwrap();
        let mut seed = restart_seed::Seed::of(&mailbox, &op).await.unwrap();
        assert!(matches!(
            seed.admit(
                &mailbox,
                ("!restart", "tester"),
                restart_seed::Target {
                    nonce: Some(&record.execution_nonce),
                    dispatch: None,
                },
            )
            .await,
            restart_seed::Admitted::Created
        ));
        let front = grant_stalled_for_tests(mailbox.clone(), CHANNEL)
            .await
            .unwrap();
        assert_eq!((drive.handoff)(front).await, Ok(()));
        assert_eq!(idle_calls.load(Ordering::SeqCst), 1);
        assert_eq!(core.world().sessions[0].typed.len(), 1);

        let next_msg = CHANNEL + 102;
        let next_turn = format!("discord:{CHANNEL}:{next_msg}");
        let mut next_ctx = start::HeadlessProvenance {
            owner: (1, "routine-runtime"),
            source: Some("routine-runtime"),
            metadata: Some(json!({
                "routine_id": "r-hold",
                "interrupt_policy": "next_turn"
            })),
            channel_hint: None,
            dm: None,
        }
        .json(&next_turn);
        let (next_item, next_ticket) =
            start::original(&mailbox, (&next_turn, CHANNEL, "routine next turn"), &mut next_ctx)
                .await
                .unwrap();
        assert!(matches!(
            admission::admit_with_context(&mailbox, &next_item, next_ticket, next_ctx).await,
            Admission::Accepted(_)
        ));
        let front = grant_stalled_for_tests(mailbox.clone(), CHANNEL)
            .await
            .unwrap();
        let held = (drive.handoff)(front).await;
        assert_eq!(
            held.unwrap_err().proof(),
            Refusal::BeforeKey(Cause::TurnRunning)
        );
        assert_eq!(idle_calls.load(Ordering::SeqCst), 1);
        assert_eq!(core.world().sessions[0].typed.len(), 1);
        let kept = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front().map(|f| f.1.message_id)))
            .await
            .unwrap();
        assert_eq!(kept, Some(next_item.message_id));

        drop(drive);
        drop(restarted);
        pool.close().await;
        db.drop().await;
    });
}

#[path = "owner_input_idle_tests.rs"]
pub(super) mod idle;

#[path = "owner_input_stop_gate_tests.rs"]
mod stop_gate;
