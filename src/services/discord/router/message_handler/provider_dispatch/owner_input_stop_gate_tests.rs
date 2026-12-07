//! An owner idle submit a stop took before its first key: no key, no resend, no AI-turn wait.
use super::*;
use crate::services::provider::cancel_token_claude_interrupt::StopCancel;
use std::sync::atomic::{AtomicBool, Ordering};

/// A stop landing while the writer reads the pane, before its first key, leaves the pane keyless,
/// the attempt unconfirmed rather than resent, and no AI turn awaited.
#[test]
fn an_owner_idle_submit_a_stop_took_before_its_first_key_is_never_keyed_resent_or_awaited() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig("oi-stop-gate", 7_754_300, "normal", view("", false), IDLE);
    let path = rig.transcript();
    // The writer's pane read, its last look before the first key, waits for the stop's decision.
    let dir = rig.f.root.path().join("stop-gate");
    fs::create_dir_all(&dir).unwrap();
    let (reading, go, shim) = (
        dir.join("reading"),
        dir.join("go"),
        rig.f.root.path().join("tmux"),
    );
    let original = fs::read_to_string(&shim).unwrap();
    let hook = format!(
        "case \"$*\" in *pane_dead*) if [ ! -f '{r}' ]; then touch '{r}'; while [ ! -f '{g}' ]; do sleep 0.01; done; fi ;; esac\n",
        r = reading.display(),
        g = go.display()
    );
    fs::write(
        &shim,
        original.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{hook}"), 1),
    )
    .unwrap();
    let claim = rig.claim(&rig.granted_front()).unwrap();
    let mut owner = rig.registration(
        &ProviderKind::Claude,
        target::Phase::Idle,
        &path,
        Execution::LocalTui,
    );
    let awaited = Arc::new(AtomicBool::new(false));
    let seen = awaited.clone();
    owner.until_done = Some(Box::new(move || {
        seen.store(true, Ordering::SeqCst);
        Ok(())
    }));
    let (settled, _) = tokio::sync::oneshot::channel();
    let mut token = None;
    let result = rig.with_turn(&ProviderKind::Claude, Some(&rig.name), |turn, sender| {
        let cancel = turn.cancel.clone();
        cancel.native_stop.receipt_sink().arm_first_key();
        token = Some(cancel.clone());
        let stopper = std::thread::spawn(move || {
            wait("writer reads the pane", || reading.exists());
            let stop = StopCancel::decide(Some(cancel), "!stop".into());
            fs::write(go, "").unwrap();
            matches!(stop, StopCancel::Published(_))
        });
        let result = execute_front(turn, sender, claim, owner, settled);
        assert!(stopper.join().unwrap(), "the stop published main's cancel");
        result
    });
    fs::write(&shim, &original).unwrap();
    let token = token.unwrap();
    let sink = token.native_stop.receipt_sink();
    assert!(result.is_err(), "{result:?}");
    assert!(sink.stopped_before_key());
    assert!(rig.events().is_empty(), "no key reached the pane");
    assert!(!awaited.load(Ordering::SeqCst), "no AI turn is awaited");
    let snapshot = rig.snapshot();
    eprintln!("stop gate snapshot={snapshot}");
    assert_eq!(
        snapshot["retained_inputs"],
        json!([]),
        "nothing held to resend: {snapshot}"
    );
    assert!(
        !snapshot["head_injection"].is_null(),
        "the attempt stays unconfirmed: {snapshot}"
    );
}

/// A Codex writer never consults the gate, so a stop after its paste still leaves the AI turn awaited.
#[test]
fn a_codex_idle_write_a_stop_found_ungated_still_awaits_its_ai_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = super::super::codex_tests::codex_rig_on("oi-stop-codex", 7_754_310, true);
    // The pane is replaced after the paste so the Enter fails, and the Enter waits for the stop.
    rig.mark("swap-after", "paste");
    let dir = rig.f.root.path().join("stop-codex");
    fs::create_dir_all(&dir).unwrap();
    let (entering, go, shim) = (
        dir.join("entering"),
        dir.join("go"),
        rig.f.root.path().join("tmux"),
    );
    let original = fs::read_to_string(&shim).unwrap();
    let hook = format!(
        "case \"$*\" in *Enter*) if [ ! -f '{e}' ]; then touch '{e}'; n=0; while [ ! -f '{g}' ] && [ $n -lt 1000 ]; do sleep 0.01; n=$((n+1)); done; fi ;; esac\n",
        e = entering.display(),
        g = go.display()
    );
    fs::write(
        &shim,
        original.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{hook}"), 1),
    )
    .unwrap();
    let claim = rig.claim(&rig.granted_front()).unwrap();
    let path = rig.transcript();
    let mut owner = rig.registration(
        &ProviderKind::Codex,
        target::Phase::Idle,
        &path,
        Execution::LocalTui,
    );
    let awaited = Arc::new(AtomicBool::new(false));
    let seen = awaited.clone();
    owner.until_done = Some(Box::new(move || {
        seen.store(true, Ordering::SeqCst);
        Ok(())
    }));
    let (settled, _) = tokio::sync::oneshot::channel();
    let result = rig.with_turn(&ProviderKind::Codex, Some(&rig.name), |turn, sender| {
        let cancel = turn.cancel.clone();
        cancel.native_stop.receipt_sink().arm_first_key();
        let stopper = std::thread::spawn(move || {
            wait("the writer reaches its Enter", || entering.exists());
            let stop = StopCancel::decide(Some(cancel), "!stop".into());
            fs::write(go, "").unwrap();
            matches!(stop, StopCancel::Published(_))
        });
        let result = execute_front(turn, sender, claim, owner, settled);
        assert!(stopper.join().unwrap(), "the stop published main's cancel");
        result
    });
    fs::write(&shim, &original).unwrap();
    assert!(
        result.as_ref().is_err_and(|e| !effect::surely_unsent(e)),
        "{result:?}"
    );
    assert!(
        rig.events().contains(&"paste".to_string()),
        "{:?}",
        rig.events()
    );
    assert!(
        awaited.load(Ordering::SeqCst),
        "the AI turn the paste may start is awaited"
    );
}

/// A stop that took the idle writer's gate outranks the hold the writer meets after it, a pane
/// read that fails: unconfirmed, never held to resend once the pane reads again.
#[test]
fn an_owner_idle_submit_held_after_a_stop_took_its_gate_is_never_kept_to_resend() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = rig("oi-stop-held", 7_754_340, "normal", view("", false), IDLE);
    let path = rig.transcript();
    let dir = rig.f.root.path().join("stop-held");
    fs::create_dir_all(&dir).unwrap();
    let (reading, go, unread, shim) = (
        dir.join("reading"),
        dir.join("go"),
        dir.join("unread"),
        rig.f.root.path().join("tmux"),
    );
    let original = fs::read_to_string(&shim).unwrap();
    let hook = format!(
        "case \"$*\" in *pane_dead*) if [ ! -f '{r}' ]; then touch '{r}'; while [ ! -f '{g}' ]; do sleep 0.01; done; [ -f '{u}' ] && exit 1; fi ;; esac\n",
        r = reading.display(),
        g = go.display(),
        u = unread.display()
    );
    fs::write(
        &shim,
        original.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{hook}"), 1),
    )
    .unwrap();
    let claim = rig.claim(&rig.granted_front()).unwrap();
    let owner = rig.registration(
        &ProviderKind::Claude,
        target::Phase::Idle,
        &path,
        Execution::LocalTui,
    );
    let (settled, _) = tokio::sync::oneshot::channel();
    let result = rig.with_turn(&ProviderKind::Claude, Some(&rig.name), |turn, sender| {
        let cancel = turn.cancel.clone();
        cancel.native_stop.receipt_sink().arm_first_key();
        let stopper = std::thread::spawn(move || {
            wait("writer reads the pane", || reading.exists());
            let stop = StopCancel::decide(Some(cancel), "!stop".into());
            // The held pane read then fails, so the writer holds before its first key.
            fs::write(unread, "").unwrap();
            fs::write(go, "").unwrap();
            matches!(stop, StopCancel::Published(_))
        });
        let result = execute_front(turn, sender, claim, owner, settled);
        assert!(stopper.join().unwrap(), "the stop published main's cancel");
        result
    });
    fs::write(&shim, &original).unwrap();
    assert!(
        result.as_ref().is_err_and(|e| !effect::surely_unsent(e)),
        "unconfirmed: {result:?}"
    );
    assert!(rig.events().is_empty(), "no key reached the pane");
    let snapshot = rig.snapshot();
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    assert!(!snapshot["head_injection"].is_null(), "{snapshot}");
    let requeue = rig
        .mailbox
        .v2_request(|slot| slot.as_mut().unwrap().requeue_known_not_sent());
    assert_eq!(
        rig.runtime.block_on(requeue).unwrap().len(),
        0,
        "nothing goes back in line"
    );
}

/// An owner cold first prompt on an armed token whose composer liveness read, after readiness, is
/// held and then fails; a stop takes the gate during the hold when `stop`.
fn cold_first_prompt_held(name: &str, channel: u64, stop: bool) -> (Result<(), String>, Rig) {
    let rig = rig(name, channel, "normal", view("", false), IDLE);
    let dir = rig.f.root.path().join("cold-held");
    fs::create_dir_all(&dir).unwrap();
    let (reading, go, shim) = (
        dir.join("reading"),
        dir.join("go"),
        rig.f.root.path().join("tmux"),
    );
    let original = fs::read_to_string(&shim).unwrap();
    // Only the busy-inject composer read passes `-u`; readiness reads pane liveness otherwise.
    let hook = format!(
        "case \"$*\" in \"-u display-message\"*pane_dead*) if [ ! -f '{r}' ]; then touch '{r}'; while [ ! -f '{g}' ]; do sleep 0.01; done; exit 1; fi ;; esac\n",
        r = reading.display(),
        g = go.display()
    );
    fs::write(
        &shim,
        original.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{hook}"), 1),
    )
    .unwrap();
    let token = Arc::new(CancelToken::new());
    token.native_stop.receipt_sink().arm_first_key();
    let stopper = token.clone();
    let other = std::thread::spawn(move || {
        wait("the cold writer reads the composer", || reading.exists());
        if stop {
            let decided = StopCancel::decide(Some(stopper), "!stop".into());
            assert!(matches!(decided, StopCancel::Published(_)), "main cancels");
        }
        fs::write(go, "").unwrap();
    });
    let target = scope::created_tmux_target("claude", &rig.name).unwrap();
    let source = json!({"kind":"pre_source","expected_session_id":null,
        "expected_transcript":null,"binding_watermark":null});
    let (transcript, pane) = (rig.transcript().display().to_string(), rig.name.clone());
    let submit: scope::CreatedSubmit = Box::new(move |frame| {
        crate::services::claude::first_input::submit(&transcript, 0, Some(&token), &pane, &frame)
            .map(drop)
    });
    let hook = created(
        prepared_before_launch(&rig),
        PROMPT.into(),
        (scope::Lineage::Created, None),
        (None, reply_once(None)),
    );
    let result = {
        let _entered = rig.runtime.enter();
        hook(scope::Lineage::Created, target, source, None, submit)
    };
    other.join().unwrap();
    fs::write(&shim, &original).unwrap();
    (result, rig)
}

/// Whether the owner would hand its front to the next drain.
fn front_offered(rig: &Rig) -> bool {
    let front = rig
        .mailbox
        .v2_request(|slot| Ok::<_, String>(slot.as_mut().ok_or("no owner")?.front().is_some()));
    rig.runtime.block_on(front).unwrap()
}

/// A stop that took a cold first prompt's gate outranks the hold its failed composer read records:
/// unconfirmed, nothing retained, and the next drain is offered nothing to send again.
#[test]
fn a_cold_first_prompt_held_after_a_stop_took_its_gate_is_never_sent_again() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (result, rig) = cold_first_prompt_held("oc-stop-cold", 7_754_350, true);
    assert!(
        result.as_ref().is_err_and(|e| !effect::surely_unsent(e)),
        "unconfirmed: {result:?}"
    );
    assert!(rig.events().is_empty(), "no key: {:?}", rig.events());
    let snapshot = rig.snapshot();
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    assert!(!snapshot["head_injection"].is_null(), "Unknown: {snapshot}");
    assert!(!front_offered(&rig), "no drain resends it: {snapshot}");
}

#[test]
fn cold_claude_first_input_waits_for_the_same_execution() {
    use crate::services::discord::queue_io::input_owner::effect::{
        cold_claude, cold_claude_fixture, publish_cold_execution, unsent,
    };
    use crate::services::discord::queue_io::input_owner::{drive, held_watch};
    use adk_test_support::test_support::wait::await_within;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::after_shared_test_env_lock();
    let root = fixture.root.path();
    // Keep all real tmux operations except reads of physical identity and the lost Enter reply.
    let shim = root.join("tmux");
    fs::copy(&shim, root.join("fixture-tmux")).unwrap();
    fs::write(
        &shim,
        r#"#!/bin/sh
d=${0%/*}
case "$*" in
  *'#{pid} #{session_id} #{window_id} #{pane_id} #{pane_pid}')
    if test -f "$d/first-identity"; then
      rm "$d/first-identity"
    else
      test -f "$d/identity" || exit 1
    fi ;;
  *if-shell*' Enter ; display-message -p PINNED_KEY_APPLIED'*)
    if test -f "$d/lost-enter"; then
      "$d/fixture-tmux" "$@" >/dev/null
      exit 1
    fi ;;
esac
exec "$d/fixture-tmux" "$@"
"#,
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let registry = ChannelMailboxRegistry::default();
    let cap = Duration::from_secs(8);
    let queue = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/input-owner-cold");
    fs::create_dir_all(&queue).unwrap();
    let frame = "first + attachments\nsecond source";
    const SID: &str = "ee4fac8d-2dcc-4eff-af31-42f41c0c8748";
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Scenario {
        Unobserved,
        Expired,
        LostEnterReply,
        UnobservedAtFirstKey,
        Replaced,
        PaneReplaced,
        ReplacedAfterBoot,
    }
    for (scenario, name, channel) in [
        (Scenario::Unobserved, "cold-recovered", 8_652_001),
        (Scenario::Expired, "cold-expired", 8_652_002),
        (Scenario::LostEnterReply, "cold-uncertain", 8_652_003),
        (Scenario::UnobservedAtFirstKey, "cold-first-key", 8_652_004),
        (Scenario::Replaced, "cold-replaced", 8_652_005),
        (Scenario::PaneReplaced, "cold-pane-replaced", 8_652_006),
        (Scenario::ReplacedAfterBoot, "cold-boot-replaced", 8_652_007),
    ] {
        let waiting = scenario != Scenario::LostEnterReply;
        let boot = scenario == Scenario::ReplacedAfterBoot;
        let replaced = boot || scenario == Scenario::Replaced;
        let pane_replaced = scenario == Scenario::PaneReplaced;
        let expired = scenario == Scenario::Expired;
        let payloads = usize::from(boot || (!replaced && !pane_replaced && !expired));
        let _staged = boot.then(|| {
            crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel)
        });
        let (target, transcript) = cold_claude_fixture(&fixture, name, channel, frame);
        if pane_replaced || scenario == Scenario::UnobservedAtFirstKey {
            fs::write(root.join("first-identity"), "").unwrap();
        }
        if scenario == Scenario::LostEnterReply {
            fs::write(root.join("lost-enter"), "").unwrap();
        }
        let identity = root.join("identity");
        if !waiting {
            fs::write(&identity, "").unwrap();
        }
        let pane = root.join(name);
        let keys = |file| fs::read(pane.join(file)).unwrap_or_default().len();
        let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
        let message = 8_000_000_000_000_000_000u64 + channel;
        let path = queue.join(format!("{channel}.json"));
        let live_target = Arc::new(std::sync::Mutex::new(target.clone()));
        let next_frame = "later + attachments\nsecond source";
        let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
        let count_notices = |snapshot: &serde_json::Value| {
            ["retained_inputs", "refused_inputs", "refused_fronts"]
                .into_iter()
                .flat_map(|key| snapshot[key].as_array().into_iter().flatten())
                .filter(|entry| entry["notice"]["enqueued"] == false)
                .count()
        };
        runtime.block_on(async {
            mailbox.v2_adopt(path.clone(), name.into()).await.unwrap();
            let original = serde_json::from_value(json!({
                "author_id":7, "channel_id":channel, "message_id":message,
                "source_message_ids":[message], "queued_generation":1, "text":frame,
            })).unwrap();
            mailbox.v2_admit_ticket(original, name.into()).await.unwrap();
            let idle: drive::Handoff = {
                    let mailbox = mailbox.clone();
                    let initial = AtomicBool::new(true);
                    let (live_target, transcript) = (live_target.clone(), transcript.clone());
                    Arc::new(move |front| {
                        let mailbox = mailbox.clone();
                        let first_submit = initial.swap(false, Ordering::SeqCst);
                        let prepared = PreparedPayload {
                            frame: front.1.text.clone(),
                            sources: vec![],
                            attempt: json!({
                                "nonce":uuid::Uuid::new_v4().simple().to_string(), "provider":"claude",
                                "target":*live_target.lock().unwrap(), "source":{"kind":"pre_source","expected_session_id":SID,
                                "expected_transcript":transcript,"binding_watermark":null}
                            }),
                        };
                        let leaf = cold_claude(name.into(), transcript.display().to_string(), 0, Arc::default());
                        Box::pin(async move {
                            let claim = drive::claim_turn(&mailbox, front.1.message_id, &front).await?
                                .ok_or("cold front not granted")?;
                            if !first_submit && front.1.message_id == message {
                                let result = execute_cold_retry_for_test(mailbox, claim, channel, name.into()).await;
                                if replaced {
                                    assert_eq!(result, Err(unsent("cold pane execution unavailable".into())));
                                }
                                if pane_replaced {
                                    assert!(result.as_ref().is_err_and(|e| effect::surely_unsent(e)), "{result:?}");
                                }
                                return result;
                            }
                            match pump::submit_front(&mailbox, Some(claim), prepared, Arc::new(move || chrono::Utc::now().timestamp_millis() as u64), leaf).await? {
                                Completion::Submitted => Ok(()),
                                other => Err(format!("{other:?}")),
                            }
                        })
                    })
            };
            let mut drive = owner_drive(
                (mailbox.clone(), None),
                (crate::services::provider::ProviderKind::Claude, channel),
                idle,
                None,
            );
            Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
                let _ = settled.send(());
                Box::pin(async {})
            }));
            let snapshot = || mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
            if boot {
                // The pre-restart handoff saves the hold. Only the restarted drive owns a timer.
                let front = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert!(owner.grant_front(&front)?);
                    Ok(front)
                }).await.unwrap();
                assert!((drive.handoff)(front).await.is_err());
            } else {
                drive::wake(drive.clone());
                await_within(passes.recv(), cap).await.unwrap();
            }
            if waiting {
                let held = snapshot().await.unwrap();
                let due = held["readiness_holds"][0]["due_at_ms"].as_u64()
                    .unwrap_or_else(|| panic!("{name} original missing readiness due: {held}"));
                assert_eq!(keys("received"), 0, "{name}");
                assert_eq!(count_notices(&held), 0, "{name}");
                let cold = &held["readiness_holds"][0]["cold_pane"]["attempt"];
                assert_eq!(cold["target"], target, "{name}");
                assert_eq!(cold["source"]["expected_session_id"], SID, "{name}");
                assert_eq!(cold["source"]["expected_transcript"], json!(transcript), "{name}");
                for _ in 0..2 {
                    let (_, read) = held_watch::watch_observed(drive.clone(), message);
                    assert_eq!(await_within(read, cap).await.unwrap().verdict, held_watch::Verdict::Keep);
                }
                assert_eq!(keys("received"), 0, "{name}");
                assert_eq!(snapshot().await.unwrap()["readiness_holds"][0]["due_at_ms"], due);
                if boot {
                    let after_cap = held["readiness_holds"][0]["started_at_ms"].as_u64().unwrap() + 600_001;
                    drive::test_clock::pin(channel, after_cap);
                    mailbox.v2_adopt(path, name.into()).await.unwrap();
                    mailbox.v2_request(move |slot| {
                        let owner = slot.as_mut().unwrap();
                        owner.boot_tick(after_cap)?;
                        assert!(owner.front_awaits_boot_read());
                        owner.tick(after_cap)?;
                        assert_eq!(owner.front().unwrap().1.message_id, message);
                        Ok(())
                    }).await.unwrap();

                    let replacement = publish_cold_execution(name, channel);
                    assert_ne!(replacement["execution_nonce"], target["execution_nonce"]);
                    *live_target.lock().unwrap() = replacement;
                    fs::write(&identity, "").unwrap();
                    drive::wake(drive.clone());
                    await_within(passes.recv(), cap).await.unwrap();
                    await_within(passes.recv(), cap).await.unwrap();
                    let retained = snapshot().await.unwrap();
                    assert_eq!(retained["items"], json!([]), "{retained}");
                    assert!(retained["head_injection"].is_null(), "{retained}");
                    assert_eq!(retained["retained_inputs"].as_array().unwrap().len(), 1, "{retained}");
                    let original = &retained["retained_inputs"][0];
                    assert_eq!(original["input"]["original"]["message_id"], message);
                    assert_eq!(original["disposition"], "known_not_sent");
                    assert_eq!(original["notice"]["kind"], "retained_retry_required");
                    assert_eq!(count_notices(&retained), 1, "{retained}");
                    assert_eq!(keys("received"), 0, "{name}");

                    crate::services::claude_tui::readiness::test_support::pre_source(name, &transcript);
                    fs::write(pane.join("expected"), next_frame).unwrap();
                    fs::write(pane.join("own"), crate::services::claude_tui::input::submission::tests::screen(next_frame)).unwrap();
                    let next = serde_json::from_value(json!({
                        "author_id":7, "channel_id":channel, "message_id":message + 1,
                        "source_message_ids":[message + 1], "queued_generation":1, "text":next_frame,
                    })).unwrap();
                    mailbox.v2_admit_ticket(next, format!("{name}-next")).await.unwrap();
                    drive::wake(drive);
                    await_within(passes.recv(), cap).await.unwrap();
                    let after = snapshot().await.unwrap();
                    assert_eq!(after["items"], json!([]), "{after}");
                    assert!(after["head_injection"].is_null(), "{after}");
                    assert_eq!(count_notices(&after), 1, "{after}");
                    return;
                }
                if expired {
                    mailbox.v2_request(move |slot| {
                        let owner = slot.as_mut().unwrap();
                        owner.tick(due)?;
                        owner.tick(due + 1)
                    }).await.unwrap();
                }
                let (_, read) = held_watch::watch_observed(drive.clone(), message);
                if replaced {
                    let replacement = publish_cold_execution(name, channel);
                    assert_ne!(replacement["execution_nonce"], target["execution_nonce"]);
                }
                if pane_replaced {
                    let old = &held["readiness_holds"][0]["cold_pane"]["epoch"];
                    assert_eq!(old["execution_nonce"], target["execution_nonce"]);
                    fs::remove_file(pane.join("ready")).unwrap();
                    let command = format!(
                        "exec python3 '{}' '{}'",
                        root.join("frame-renderer.py").display(),
                        pane.display()
                    );
                    fixture.tmux(&["respawn-pane", "-k", "-t", name, &command]);
                    wait("replacement pane", || pane.join("ready").is_file());
                    let pid = fixture.tmux(&["display-message", "-p", "-t", name, "#{pane_pid}"]);
                    assert_ne!(old["physical"][4], pid);
                }
                fs::write(&identity, "").unwrap();
                let verdict = await_within(read, cap).await.unwrap().verdict;
                if replaced || pane_replaced {
                    assert_eq!(verdict, held_watch::Verdict::End);
                    // A different source of wakes may still offer this front to dispatch.
                    drive::wake(drive.clone());
                } else {
                    assert_eq!(verdict, held_watch::Verdict::Wake);
                }
                await_within(passes.recv(), cap).await.unwrap();
                let next = snapshot().await.unwrap();
                assert!(next["head_injection"].is_null(), "{next}");
                if replaced {
                    assert_eq!(next["items"][0]["message_id"], message);
                    assert_eq!(next["readiness_holds"][0]["due_at_ms"], due);
                } else {
                    assert_eq!(next["items"], json!([]));
                }
                if pane_replaced {
                    assert_eq!(next["retained_inputs"][0]["disposition"], "known_not_sent");
                    assert!(mailbox.v2_request(|slot| {
                        Ok(slot.as_mut().unwrap().requeue_known_not_sent()?.is_empty())
                    }).await.unwrap());
                    drive::wake(drive);
                    await_within(passes.recv(), cap).await.unwrap();
                    assert!(snapshot().await.unwrap()["head_injection"].is_null());
                    assert_eq!(keys("received"), 0, "{name}");
                }
            } else {
                assert_eq!(snapshot().await.unwrap()["head_injection"]["phase"], "unknown");
                drive::wake(drive);
                await_within(passes.recv(), cap).await.unwrap();
            }
            assert_eq!(count_notices(&snapshot().await.unwrap()), usize::from(expired || pane_replaced), "{name}");
        });
        if payloads > 0 {
            crate::services::claude_tui::input::submission::tests::wait("first Enter", || {
                keys("enters") > 0
            });
            assert_eq!(
                fs::read_to_string(pane.join("frame")).unwrap(),
                if boot { next_frame } else { frame }
            );
        }
        assert_eq!(keys("payloads"), payloads, "{name}");
        assert_eq!(keys("enters"), payloads, "{name}");
        let received = fs::read(pane.join("received")).unwrap_or_default();
        assert_eq!(
            received
                .windows(frame.len())
                .filter(|bytes| *bytes == frame.as_bytes())
                .count(),
            usize::from(payloads != 0 && !boot),
            "{name}"
        );
        fs::remove_file(identity).unwrap();
        if scenario == Scenario::LostEnterReply {
            fs::remove_file(root.join("lost-enter")).unwrap();
        }
    }
}
