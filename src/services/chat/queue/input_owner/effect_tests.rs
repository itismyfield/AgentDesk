use super::*;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use serde_json::json;

#[test]
fn a_held_original_outlives_its_due_and_a_turn_wait_ends_its_episode() {
    use crate::services::chat::queue::v2_cold_fixture_test_support::v2_cold_fixture;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let channel = 8_459_231;
    let _switch = owner_input::force_pre_key_hold_for_test(channel);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(crate::domain::ids::ChannelId::new(channel));
    let attempt = |nonce: String| {
        json!({"nonce":nonce,"provider":"claude",
               "target":{"host":"herdr_core","owner":"fixture","root":"/test","execution_nonce":"boot"},
               "source":{"kind":"pre_source","expected_session_id":null,
                         "expected_transcript":null,"binding_watermark":null}})
    };
    const WINDOW: &str = "preparation window ended";
    let rows: [(u64, &str, Cause, fn(NoKey) -> Completion, usize); 4] = [
        (1_000, WINDOW, Cause::Other, Completion::Refused, 1),
        (700_000, WINDOW, Cause::Other, Completion::Refused, 1),
        (700_001, MODAL, Cause::Modal, Completion::Held, 0),
        (700_002, WINDOW, Cause::Other, Completion::Refused, 1),
    ];
    runtime.block_on(async {
        let path = crate::config::runtime_root()
            .unwrap()
            .join(format!("effect-{channel}.json"));
        let first = attempt("first".into());
        v2_cold_fixture(&mailbox, path, first, "fixture original".into(), channel)
            .await
            .unwrap();
        for (row, (now, reason, cause, leaf, holds)) in rows.into_iter().enumerate() {
            if row == 3 {
                let granted =
                    super::super::drive::grant_stalled_for_tests(mailbox.clone(), channel);
                assert!(granted.await.is_some(), "the held front is granted again");
            }
            if row > 0 {
                let attempt = attempt(format!("retry-{row}"));
                let reserved = mailbox.v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("owner absent")?;
                    let payload =
                        json!({"frame":"fixture original","digest":"fixture","attribution":{}});
                    let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
                    let payload = serde_json::from_value(payload).map_err(|e| e.to_string())?;
                    owner.reserve(attempt, payload).map(drop)
                });
                reserved.await.unwrap();
            }
            let leaf: Leaf = Box::new(move |_| {
                owner_input::vetoed(reason);
                Ok(leaf(NoKey::new(cause, reason)))
            });
            run(&mailbox, Arc::new(move || now), leaf).await.unwrap();
            let state = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
            let state = state.await.unwrap();
            assert_eq!(state["items"][0]["text"], "fixture original", "row {row}");
            let held = state["readiness_holds"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert_eq!(held.len(), holds, "row {row}: {state}");
            if reason == MODAL {
                let claimed = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("owner absent")?;
                    let due = owner.hold_notice_due();
                    let early = owner.claim_hold_notice(31_000)?;
                    Ok((due, early, owner.claim_hold_notice(900_000)?))
                });
                assert_eq!(claimed.await.unwrap(), (None, None, None), "row {row}");
            }
            let Some(hold) = held.first() else { continue };
            match row {
                3 => assert_eq!(hold["cause"], "first_attempt", "counted from its grant"),
                _ => assert_eq!(hold["started_at_ms"], 1_000, "row {row}: the first clock"),
            }
        }
    });
}

#[test]
fn send_proof_and_hold_are_independent_of_display_text() {
    use super::super::ingress::Hold;
    use super::super::refusal::Refusal;

    for detail in [
        "writer guard",
        "modal or TurnChanged mentioned by the writer guard",
    ] {
        let error = Completion::NotSent(NoKey::new(Cause::WriterBusy, detail))
            .for_handoff()
            .unwrap_err();
        assert!(error.proof().surely_unsent());
        assert_eq!(
            Hold::from_refusal(error.proof()),
            Some(Hold::ScreenContention)
        );
        assert_eq!(error.as_str(), format!("NotSent({detail:?})"));
    }

    let detail = "NotSent(\"Modal\")";
    let uncertain = Completion::WriteUncertain(detail.into())
        .for_handoff()
        .unwrap_err();
    assert_eq!(uncertain.proof(), Refusal::Unknown);
    assert_eq!(Hold::from_refusal(uncertain.proof()), None);
    assert_eq!(Failure::from(detail).proof(), Refusal::Unknown);
}

#[test]
fn an_error_description_cannot_grant_or_change_send_proof() {
    use super::super::ingress::Hold;
    use super::super::refusal::Refusal;

    for detail in ["owner_start_failed", "a detail with a nul: \0"] {
        let wire = format!("NotSent({detail:?})");
        let proved = Failure::before_key(wire.clone());
        assert!(proved.proof().surely_unsent());
        assert_eq!(proved.as_str(), wire);
        assert_eq!(Failure::from(wire).proof(), Refusal::Unknown);
    }

    let modal = Failure::veto(NoKey::new(Cause::Modal, "unrelated display text"));
    assert_eq!(Hold::from_refusal(modal.proof()), Some(Hold::Modal));
    let opaque = Failure::before_key("input_target_refused: Waits(Modal)");
    assert_eq!(Hold::from_refusal(opaque.proof()), None);
}

fn owned_launch(
    queue: &ChannelMailboxHandle,
    claim: super::super::drive::FrontClaim,
    (provider, channel): (String, u64),
    nonce: String,
    before: impl FnOnce() + 'static,
) -> owner_input::LaunchHook {
    let queue = queue.clone();
    Box::new(move |_, target, source, writer, submit| {
        let attempt = serde_json::from_value(json!({
            "nonce":nonce, "provider":provider, "target":target, "source":source
        }))
        .unwrap();
        let payload = serde_json::from_value(json!({
            "frame":claim.front().1.text, "digest":"fixture", "attribution":{}
        }))
        .unwrap();
        let runtime = tokio::runtime::Handle::current();
        runtime
            .block_on(queue.v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                let grant = (claim.front(), claim.number());
                owner
                    .reserve_claimed(grant, attempt, payload)
                    .map(drop)
                    .map_err(String::from)
            }))
            .unwrap();
        before();
        let clock = Arc::new(move || super::super::drive::wall_ms(channel));
        let leaf = created(submit, writer);
        let result = runtime.block_on(run(&queue, clock, leaf)).unwrap();
        result.for_handoff().map_err(String::from)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_setting_waits_for_the_codex_compaction_and_its_message_arrives_once_pg() {
    use super::super::drive;
    use crate::domain::provider::ProviderKind::Codex;
    use crate::services::session_host::{HostKind, hosted_turn_launch::tests::Rig};
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    const TEXT: &str = "압축 중에 보낸 글";
    for (kind, stalled, channel) in [
        (HostKind::HerdrCore, false, 9_307_151),
        (HostKind::Rex, false, 9_307_152),
        (HostKind::HerdrCore, true, 9_307_153),
    ] {
        let case = format!("{kind:?} stalled={stalled}");
        let mut rig = Rig::start(kind, Codex, channel).await;
        rig.answers();
        rig.turn().unwrap();
        let nonce = rig.record().execution_nonce;
        let path = rig.transcript(&rig.conversation());
        let rollout = std::fs::File::options().append(true).open(path).unwrap();
        let log = |event: &str| {
            let payload = json!({"type":event,"turn_id":"compact","root_turn_id":"compact"});
            writeln!(
                &rollout,
                "{}",
                json!({"type":"event_msg","payload":payload})
            )
            .unwrap();
        };
        log("task_started");
        rig.swallows();
        (rig.model, rig.fast) = (Some("gpt-5.5"), Some(true));
        let registry = ChannelMailboxRegistry::default();
        let id = crate::domain::ids::ChannelId::new(channel);
        let mailbox = registry.handle(id);
        let queue =
            crate::services::turn_orchestrator::pending_queue_file_path(&Codex, "fixture", id)
                .unwrap();
        mailbox
            .v2_adopt(queue, "codex/fixture".into())
            .await
            .unwrap();
        let message = channel + 100;
        let original = serde_json::from_value(json!({
            "author_id":7,"channel_id":channel,"message_id":message,
            "source_message_ids":[message],"queued_generation":1,"text":TEXT
        }))
        .unwrap();
        mailbox
            .v2_admit_ticket(original, "original".into())
            .await
            .unwrap();
        for ended in [false, true] {
            if ended {
                if stalled {
                    let old = SystemTime::now() - Duration::from_secs(601);
                    rollout.set_modified(old).unwrap();
                } else {
                    log("task_complete");
                }
                rig.answers();
            }
            let front = drive::grant_stalled_for_tests(mailbox.clone(), channel)
                .await
                .unwrap_or_else(|| panic!("{case} ended={ended}: no front"));
            let claim = drive::claim_turn(&mailbox, message, &front)
                .await
                .unwrap()
                .unwrap();
            let nonce = format!("attempt-{ended}");
            let hook = owned_launch(&mailbox, claim, ("codex".into(), channel), nonce, || {});
            let guard = owner_input::install_launch(hook);
            let result = guard.finish(rig.turn(), || "missing owner".into());
            assert_eq!(result.is_ok(), ended, "{case}: {result:?}");
            let world = rig.core(kind).world();
            assert!(world.sessions[0].live, "{case} ended={ended}");
            assert_eq!(
                world.sessions[0].typed[1..].is_empty(),
                !ended,
                "{case}: {:?}",
                world.sessions[0].typed
            );
        }
        assert_eq!(rig.record().execution_nonce, nonce, "{case}");
        let left = drive::grant_stalled_for_tests(mailbox.clone(), channel).await;
        assert!(left.is_none(), "{case}");
        let world = rig.core(kind).world();
        assert_eq!(world.sessions.len(), 1, "{case}");
        let typed = &world.sessions[0].typed[1..];
        assert_eq!(typed[0], "/model gpt-5.5 --speed=fast", "{case}");
        let texts: Vec<_> = typed[1..].iter().map(|text| text.trim_end()).collect();
        assert_eq!(texts, [TEXT], "{case}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_waits_for_an_open_codex_menu_and_arrives_once_pg() {
    use super::super::{drive, held_watch};
    use crate::domain::provider::ProviderKind::Codex;
    use crate::services::chat::watch::activity::choice_window;
    use crate::services::session_host::model::{HostKey, HostRefusal, HostStatusObservation};
    use crate::services::session_host::registry::CoreExecution;
    use crate::services::session_host::{HostKind, HostMutation, hosted_turn_launch::tests::Rig};

    const TEXT: &str = "메뉴가 열려 있을 때 보낸 글";
    const MODELS: &str = "Select Model and Effort\n\n\
        › 1. GPT-6.2 Sol (current)  Fast, go-to model for coding and everyday work.\n  \
        2. GPT-6 Luna             Fast and affordable model for easier tasks.\n\n  \
        enter select · esc back";
    const EFFORT: &str = "Select Reasoning Level for GPT-6.2 Sol\n\n\
        › 1. Low (default)     Fast responses with lighter reasoning\n  \
        2. Medium            Balances speed and reasoning depth for everyday tasks\n  \
        3. High              Greater reasoning depth for complex problems\n  \
        4. Extra high        Extra high reasoning depth for complex problems\n  \
        5. More reasoning…   Max and Ultra consume usage limits faster\n\n  \
        enter default · s session · esc back";
    let _registry = crate::services::chat::outbound::registry::new_registry();
    for (menu, restarts, channel) in [(MODELS, false, 9_307_161), (EFFORT, true, 9_307_162)] {
        let rig = Rig::start(HostKind::HerdrCore, Codex, channel).await;
        rig.answers();
        rig.turn().unwrap();
        let run = rig.record();
        let core = CoreExecution::of(&run).unwrap();
        let look = |nonce: &str| {
            tokio::task::block_in_place(|| {
                let HostStatusObservation::Reported(status) =
                    core.host().observe_status(core.session())
                else {
                    panic!("the session reports no status");
                };
                let question =
                    choice_window::screen_question(&run, Some(&core), Some(&status)).unwrap();
                let open = question.is_some();
                let at = (&run.owner, &run.location);
                choice_window::observe(channel, at.0, at.1, nonce, false, Some(&status), question);
                open
            })
        };
        let id = crate::domain::ids::ChannelId::new(channel);
        let queue =
            crate::services::turn_orchestrator::pending_queue_file_path(&Codex, "fixture", id)
                .unwrap();
        let mut registry = ChannelMailboxRegistry::default();
        let mut mailbox = registry.handle(id);
        mailbox
            .v2_adopt(queue.clone(), "codex/fixture".into())
            .await
            .unwrap();
        let message = channel + 100;
        let original = serde_json::from_value(json!({
            "author_id":7,"channel_id":channel,"message_id":message,
            "source_message_ids":[message],"queued_generation":1,"text":TEXT
        }))
        .unwrap();
        mailbox
            .v2_admit_ticket(original, "original".into())
            .await
            .unwrap();
        {
            let mut world = rig.core(HostKind::HerdrCore).world();
            world.sessions[0].screen = menu.into();
            world.on_key = Some(Box::new(|session, key| {
                if key == "esc" {
                    session.screen.clear();
                }
            }));
        }
        assert!(look(&run.execution_nonce), "{menu}");
        let mut attempts = vec![false, true];
        if restarts {
            attempts.insert(0, false);
        }
        for (number, closed) in attempts.into_iter().enumerate() {
            if number == 1 && restarts {
                choice_window::forget_execution(channel, &run.execution_nonce);
                registry = ChannelMailboxRegistry::default();
                mailbox = registry.handle(id);
                mailbox
                    .v2_adopt(queue.clone(), "codex/fixture".into())
                    .await
                    .unwrap();
                assert!(look(&run.execution_nonce), "{menu}");
            }
            if closed {
                if !restarts {
                    assert!(look("another-execution"), "{menu}");
                }
                let pressed = tokio::task::block_in_place(|| core.press(&[HostKey::Escape]));
                assert_eq!(pressed.unwrap(), HostMutation::Confirmed, "{menu}");
                assert!(!look(&run.execution_nonce), "{menu}");
            }
            let front = drive::grant_stalled_for_tests(mailbox.clone(), channel)
                .await
                .unwrap_or_else(|| panic!("{menu} attempt={number}: no front"));
            let claim = drive::claim_turn(&mailbox, message, &front)
                .await
                .unwrap()
                .unwrap();
            let nonce = format!("attempt-{number}");
            let hook = owned_launch(&mailbox, claim, ("codex".into(), channel), nonce, || {});
            let guard = owner_input::install_launch(hook);
            let result = guard.finish(rig.turn(), || "missing owner".into());
            let typed = rig.core(HostKind::HerdrCore).world().sessions[0].typed[1..].to_vec();
            assert_eq!(typed.is_empty(), !closed, "{menu}: {typed:?}");
            assert_eq!(result.is_ok(), closed, "{menu}: {result:?}");
            if !closed {
                assert!(held_watch::has_watch(channel), "{menu}");
                let sent = tokio::task::block_in_place(|| core.submit(TEXT)).unwrap();
                let waits = HostMutation::Refused(HostRefusal::WaitingForChoice);
                assert_eq!(sent.mutation, waits, "{menu}");
            }
        }
        let left = drive::grant_stalled_for_tests(mailbox.clone(), channel).await;
        assert!(left.is_none(), "{menu}");
        let world = rig.core(HostKind::HerdrCore).world();
        assert_eq!(world.sessions.len(), 1, "{menu}");
        let texts: Vec<_> = world.sessions[0].typed[1..]
            .iter()
            .map(|text| text.trim_end())
            .collect();
        assert_eq!(texts, [TEXT], "{menu}");
        drop(world);
        choice_window::forget_execution(channel, "another-execution");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owned_first_prompt_without_delivery_keeps_the_same_front() {
    use super::super::{drive, notice};
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind::{self, Claude, Codex};
    use crate::services::session_host::{HostKind, hosted_turn_launch::tests::Rig};
    use crate::services::turn_orchestrator::pending_queue_file_path;

    const TEXT: &str = "앞에 남을 첫 질문";
    async fn check(
        kind: HostKind,
        provider: ProviderKind,
        channel: u64,
        enabled: bool,
        during: bool,
        retry: bool,
    ) {
        let case = format!("{kind:?} {provider:?} hold={enabled} during={during} retry={retry}");
        let parent = enabled.then_some(9_307_099);
        let rig = Rig::open(kind, provider.clone(), channel, parent).await;
        rig.answers();
        let _policy = enabled.then(|| owner_input::force_pre_key_hold_for_test(channel));
        assert_eq!(owner_input::pre_key_hold_enabled(channel), enabled);
        let registry = ChannelMailboxRegistry::default();
        let id = ChannelId::new(channel);
        let mailbox = registry.handle(id);
        let path = pending_queue_file_path(&provider, "fixture", id).unwrap();
        let engine = provider.as_str().to_owned();
        mailbox
            .v2_adopt(path, format!("{engine}/fixture"))
            .await
            .unwrap();
        let message = channel + 100;
        let original = serde_json::from_value(json!({
            "author_id":7,"channel_id":channel,"message_id":message,
            "source_message_ids":[message],"queued_generation":1,"text":TEXT
        }))
        .unwrap();
        mailbox
            .v2_admit_ticket(original, "original".into())
            .await
            .unwrap();
        for ready in [false, true] {
            let front = drive::grant_stalled_for_tests(mailbox.clone(), channel)
                .await
                .unwrap_or_else(|| panic!("{case} ready={ready}: no front"));
            assert_eq!(
                (
                    front.1.message_id,
                    front.1.queued_generation,
                    front.1.text.as_str()
                ),
                (message, 1, TEXT),
                "{case}"
            );
            if ready && !retry {
                let state = mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_mut().unwrap();
                        let due = owner.deadline_due().ok_or("missing hold deadline")?;
                        owner.tick(due)?;
                        owner.json()
                    })
                    .await
                    .unwrap();
                assert_eq!(state["items"], json!([]), "{case}: {state}");
                let retained = &state["retained_inputs"][0];
                assert_eq!(
                    retained["input"]["original"]["text"], TEXT,
                    "{case}: {state}"
                );
                assert_eq!(
                    retained["notice"]["kind"], "retained_retry_required",
                    "{case}"
                );
                let drain = || notice::drain(&rig.pool, &mailbox, &engine, channel, None);
                assert_eq!(drain().await, Ok(1), "{case}");
                assert_eq!(drain().await, Ok(0), "{case}");
                return;
            }
            let claim = drive::claim_turn(&mailbox, message, &front)
                .await
                .unwrap()
                .unwrap();
            let world = rig.core(kind).shared_world();
            let before = move || {
                if !ready {
                    let mut world = world.lock().unwrap();
                    if during {
                        world.on_input = Some(Box::new(|session| session.end(None)));
                    } else {
                        world.sessions[0].end(None);
                    }
                }
            };
            let nonce = format!("attempt-{ready}");
            let hook = owned_launch(&mailbox, claim, (engine.clone(), channel), nonce, before);
            let guard = owner_input::install_launch(hook);
            let result = guard.finish(rig.turn(), || "missing owner".into());
            assert_eq!(result.is_ok(), ready, "{case}: {result:?}");
            if !ready {
                assert_eq!(
                    rig.core(kind).world().sessions[0].typed.len(),
                    usize::from(during),
                    "{case}"
                );
            }
        }
        assert!(
            drive::grant_stalled_for_tests(mailbox.clone(), channel)
                .await
                .is_none()
        );
        let world = rig.core(kind).world();
        let typed: Vec<_> = world
            .sessions
            .iter()
            .flat_map(|session| session.typed.iter().map(String::as_str))
            .collect();
        assert_eq!(typed, [TEXT], "{case}");
    }

    let mut channel = 9_307_100;
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        for provider in [Claude, Codex] {
            for enabled in [false, true] {
                for (during, retry) in [(false, true), (false, false), (true, false)] {
                    channel += 1;
                    check(kind, provider.clone(), channel, enabled, during, retry).await;
                }
            }
        }
    }
}

#[test]
fn a_session_core_takes_a_busy_claude_input_once_also_while_it_asks() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::claude_tui::owner_input::with_scope;
    use crate::services::claude_tui::{busy_inject, host_input::BusyOperation};
    use crate::services::tui_input::human_frame::history::v2::in_attempt;
    use std::io::Write;
    const PROMPT: &str = "owner busy question";
    const BUSY: &str = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n\
    {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"working\"}]}}\n";

    use crate::services::session_host::{
        HostKind,
        registry::CoreExecution,
        registry::session_core_rig_tests::{CoreSession, FakeCore},
    };
    for (kind, live, admitted) in [
        (HostKind::HerdrCore, true, true),
        (HostKind::HerdrCore, false, true),
        (HostKind::Rex, true, true),
        (HostKind::Rex, false, true),
        (HostKind::Rex, true, false),
    ] {
        let (channel, core) = (7_272_571, FakeCore::start(kind));
        let (logical, nonce) = ("AgentDesk-claude-owner-core", format!("{channel:032x}"));
        let mut owner = test_support::owner(&channel.to_string());
        owner.logical_key = logical.into();
        let mut record = test_support::record(&owner, &nonce, HostedState::Bound);
        let _hosts = core.take_over(&mut record, &[]);
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("busy.jsonl");
        std::fs::write(&transcript, BUSY).unwrap();
        let log = transcript.clone();
        let entered = move |session: &mut CoreSession| {
            let row = json!({"type": "queue-operation", "operation": "enqueue",
                "content": session.typed.last(), "sessionId": "native",
                "timestamp": "2026-10-15T00:00:00.000Z"});
            let mut log = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
            writeln!(log, "{row}").unwrap();
        };
        {
            let mut world = core.world();
            world.program(|_| {}, entered);
            let session = &mut world.sessions[0];
            (session.status, session.live) = (Some("blocked"), live);
        }
        let session = CoreExecution::of(&record).unwrap();
        let writer = session.writer();
        let input = BusyClaude {
            probe_guard: None,
            operation: BusyOperation::on_pane_for_test(Arc::new(session), writer),
            session: logical.into(),
            transcript: transcript.clone(),
            channel,
            source: "discord".into(),
            author: "7".into(),
            name: "tester".into(),
            nonce: nonce.clone(),
            text: PROMPT.into(),
        };
        let frame = busy_inject::frame("discord", "7", "tester", &nonce, PROMPT);
        let completion = with_scope(
            "claude".into(),
            json!({"host": kind.as_str()}),
            channel,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || {
                let owner = ("claude", logical, nonce.as_str(), "7");
                let submit = || input.leaf()(frame.clone());
                match admitted {
                    true => in_attempt(owner, &transcript, 0, &frame, submit),
                    false => submit(),
                }
            },
        );
        let (expected, typed) = match (live, admitted) {
            (true, true) => (Completion::Submitted, vec![frame]),
            (true, false) => {
                let unregistered = NoKey::new(Cause::BufferUnavailable, "LoadFailed");
                (Completion::Held(unregistered), Vec::new())
            }
            (false, _) => {
                let gone = NoKey::new(Cause::PaneUnavailable, "PaneUnavailable");
                (Completion::Held(gone), Vec::new())
            }
        };
        assert_eq!(
            (completion, &core.world().sessions[0].typed),
            (Ok(expected), &typed),
            "{kind:?} live={live} admitted={admitted}"
        );
    }
}

#[test]
fn busy_codex_requires_a_live_writer_and_channel_attempt_before_submitting_once() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::claude_tui::busy_inject;
    use crate::services::session_host::{
        HostKind,
        registry::{CoreExecution, session_core_rig_tests::FakeCore},
    };
    use crate::services::tui_input::human_frame::history::v2::in_attempt;
    use crate::services::tui_prompt_dedupe::{register_injected_steer, withdraw_injected_steer};

    const TURN: &str = "01a11d88-ef31-7860-9d48-88926c4b1809";
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    let fixture = std::path::Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests/fixtures/codex_busy_inject/model_turn.jsonl");
    let records: String = std::fs::read_to_string(fixture)
        .unwrap()
        .lines()
        .take(11)
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&rollout, records).unwrap();
    let text = format!("{}\n@file", "line\n".repeat(512));
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        for (index, (live, registered, leased)) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
            (true, true, true),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = 7_272_580 + index as u64;
            let core = FakeCore::start(kind);
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let mut owner = test_support::owner(&channel.to_string());
            owner.provider = "codex".into();
            owner.logical_key = format!("AgentDesk-codex-owner-{channel}");
            let logical = &owner.logical_key;
            let mut record =
                test_support::record(&owner, &format!("{channel:032x}"), HostedState::Bound);
            let _hosts = core.take_over(&mut record, &[]);
            core.world().sessions[0].live = live;
            let session = CoreExecution::of(&record).unwrap();
            let writer = session.writer();
            let expected = format!("{}:{writer}", kind.as_str());
            let leaf = BusyCodex {
                writer,
                target: Arc::new(session),
                input: CodexInput {
                    session: logical.clone(),
                    rollout: rollout.clone(),
                    target_turn: TURN.into(),
                    channel,
                    message: None,
                    source: "discord".into(),
                    author: "7".into(),
                    name: "tester".into(),
                    nonce: nonce.clone(),
                    text: text.clone(),
                },
            }
            .leaf();
            let frame = busy_inject::frame("discord", "7", "tester", &nonce, &text);
            let completion = owner_input::with_scope(
                "codex".into(),
                json!({"host":kind.as_str()}),
                channel,
                Arc::new(|_| Ok(())),
                Arc::new(move |_, key| {
                    assert_eq!(key, expected);
                    leased.then_some(()).ok_or_else(|| "writer busy".into())
                }),
                Arc::new(|_| Ok(())),
                || {
                    let submit = || leaf(frame.clone());
                    if registered {
                        in_attempt(("codex", logical, &nonce, "7"), &rollout, 0, &frame, submit)
                    } else {
                        submit()
                    }
                },
            )
            .unwrap();
            if live && registered && leased {
                assert_eq!(completion, Completion::Submitted);
                assert_eq!(core.world().sessions[0].typed, [format!("{frame} ")]);
            } else {
                assert!(
                    matches!(
                        completion,
                        Completion::Held(_) | Completion::NotSent(_) | Completion::Refused(_)
                    ),
                    "{completion:?}"
                );
                assert!(core.world().sessions[0].typed.is_empty());
            }
            assert!(register_injected_steer(
                "codex", logical, &nonce, TURN, None
            ));
            withdraw_injected_steer("codex", logical, &nonce);
        }
    }
}
