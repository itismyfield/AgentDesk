use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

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
