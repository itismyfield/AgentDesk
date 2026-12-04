use super::*;
use crate::services::claude_tui::input::submission::tests::{frame_renderer, screen};
use crate::services::discord::queue_io::input_owner::pump;
use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use serde_json::json;

/// A created Claude pane takes the owner's attempt as its first prompt: the frame once, one Enter,
/// no wait for a transcript, and the attempt settles delivered.
#[test]
fn cold_claude_first_prompt_is_one_owner_attempt() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::after_shared_test_env_lock();
    let (name, channel) = ("owner-cold-claude", 7_272_521u64);
    let frame = "first + attachments\nsecond source";
    let (target, transcript) = cold_claude_fixture(&f, name, channel, frame);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let id = 8_000_000_000_000_006_521u64;
    let original: crate::services::turn_orchestrator::PendingQueueItem =
        serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel,
            "source_message_ids":[id],"queued_generation":1,"text":frame}))
        .unwrap();
    let ticket = Arc::new(std::sync::Mutex::new(None));
    let completion = runtime.block_on(async {
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join("claude/input-owner-cold");
        std::fs::create_dir_all(&dir).unwrap();
        mailbox
            .v2_adopt(dir.join(format!("{channel}.json")), "input-owner".into())
            .await
            .unwrap();
        mailbox
            .v2_request(move |s| {
                s.as_mut()
                    .unwrap()
                    .enqueue_fixture(&original)
                    .map_err(|e| format!("{e:?}"))
            })
            .await
            .unwrap();
        let prepared = PreparedPayload {
            frame: frame.into(),
            sources: vec!["s1".into(), "s2".into()],
            attempt: json!({"nonce":target["execution_nonce"],"provider":"claude",
                "target":target,
                "source":{"kind":"pre_source","expected_session_id":null,
                    "expected_transcript":null,"binding_watermark":null}}),
        };
        let leaf = cold_claude(
            name.into(),
            transcript.display().to_string(),
            0,
            ticket.clone(),
        );
        pump::submit(&mailbox, prepared, Arc::new(|| 10_000), leaf).await
    });
    assert_eq!(completion, Ok(Completion::Submitted));
    assert!(
        ticket.lock().unwrap().is_some(),
        "the observer keeps the submit's ticket"
    );
    assert!(
        !transcript.exists(),
        "a cold submit does not wait for a transcript"
    );
    let pane = f.root.path().join(name);
    assert_eq!(std::fs::read_to_string(pane.join("frame")).unwrap(), frame);
    assert_eq!(std::fs::read(pane.join("payloads")).unwrap().len(), 1);
    assert_eq!(std::fs::read(pane.join("enters")).unwrap().len(), 1);
    let snapshot = runtime
        .block_on(mailbox.v2_request(|s| s.as_ref().unwrap().json()))
        .unwrap();
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
    assert!(
        snapshot["items"].as_array().unwrap().is_empty(),
        "{snapshot}"
    );
}

fn cold_claude_fixture(
    fixture: &Fixture,
    name: &str,
    channel: u64,
    frame: &str,
) -> (serde_json::Value, std::path::PathBuf) {
    frame_renderer(
        fixture,
        name,
        frame,
        &screen(""),
        &screen(frame),
        &screen(""),
    );
    let target = publish_cold_execution(name, channel);
    let transcript = fixture.root.path().join(format!("{name}.jsonl"));
    crate::services::claude_tui::readiness::test_support::pre_source(name, &transcript);
    (target, transcript)
}

fn publish_cold_execution(name: &str, channel: u64) -> serde_json::Value {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let root = crate::services::tmux_common::current_tmux_owner_marker();
    let context = json!({"schema":1,"provider":"claude","created_at":chrono::Utc::now(),
        "execution_nonce":nonce,"tmux_session":name,"channel_id":channel,
        "owner_runtime_root":root,"host":"owner-cold-test","expected_native_session_id":null,
        "launch_mode":"fresh","provider_root":null});
    crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(
        serde_json::from_value(context).unwrap(),
    )
    .unwrap();
    let marker = crate::services::tmux_common::session_temp_path(name, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    json!({"host":"tmux","owner":name,"root":root,"execution_nonce":nonce})
}

#[test]
fn cold_claude_identity_hold() {
    use super::super::{drive, held_watch};
    use crate::services::discord::router::message_handler::{
        execute_cold_retry_for_test, owner_drive_for_test,
    };
    use adk_test_support::test_support::wait::await_within;
    use std::{
        fs,
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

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
    const SID: &str = "86520000-0000-4000-8000-000000000001";
    for (name, channel, wait, pinned, expire, uncertain, replaced, payloads, notices) in [
        (
            "cold-recovered",
            8_652_001,
            true,
            false,
            false,
            false,
            false,
            1,
            0,
        ),
        (
            "cold-expired",
            8_652_002,
            true,
            false,
            true,
            false,
            false,
            0,
            1,
        ),
        (
            "cold-uncertain",
            8_652_003,
            false,
            false,
            false,
            true,
            false,
            1,
            0,
        ),
        (
            "cold-first-key",
            8_652_004,
            true,
            true,
            false,
            false,
            false,
            1,
            0,
        ),
        (
            "cold-replaced",
            8_652_005,
            true,
            false,
            false,
            false,
            true,
            0,
            0,
        ),
    ] {
        let (target, transcript) = cold_claude_fixture(&fixture, name, channel, frame);
        if pinned {
            fs::write(root.join("first-identity"), "").unwrap();
        }
        if uncertain {
            fs::write(root.join("lost-enter"), "").unwrap();
        }
        let identity = root.join("identity");
        if !wait {
            fs::write(&identity, "").unwrap();
        }
        let pane = root.join(name);
        let keys = |file| fs::read(pane.join(file)).unwrap_or_default().len();
        let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
        let message = 8_000_000_000_000_000_000u64 + channel;
        let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
        let count_notices = |snapshot: &serde_json::Value| {
            ["retained_inputs", "refused_inputs", "refused_fronts"]
                .into_iter()
                .flat_map(|key| snapshot[key].as_array().into_iter().flatten())
                .filter(|entry| entry["notice"]["enqueued"] == false)
                .count()
        };
        runtime.block_on(async {
            mailbox.v2_adopt(queue.join(format!("{channel}.json")), name.into()).await.unwrap();
            let original = serde_json::from_value(json!({
                "author_id":7, "channel_id":channel, "message_id":message,
                "source_message_ids":[message], "queued_generation":1, "text":frame,
            })).unwrap();
            mailbox.v2_admit_ticket(original, name.into()).await.unwrap();
            drive::test_clock::pin(channel, chrono::Utc::now().timestamp_millis() as u64);
            let idle: drive::Handoff = {
                    let mailbox = mailbox.clone();
                    let initial = AtomicBool::new(true);
                    let (target, transcript) = (target.clone(), transcript.clone());
                    Arc::new(move |front| {
                        let mailbox = mailbox.clone();
                        let first_submit = initial.swap(false, Ordering::SeqCst);
                        let prepared = PreparedPayload {
                            frame: front.1.text.clone(),
                            sources: vec![],
                            attempt: json!({
                                "nonce":uuid::Uuid::new_v4().simple().to_string(), "provider":"claude",
                                "target":target, "source":{"kind":"pre_source","expected_session_id":SID,
                                "expected_transcript":transcript,"binding_watermark":null}
                            }),
                        };
                        let leaf = cold_claude(name.into(), transcript.display().to_string(), 0, Arc::default());
                        Box::pin(async move {
                            let claim = drive::claim_turn(&mailbox, message, &front).await?
                                .ok_or("cold front not granted")?;
                            if !first_submit {
                                let result = execute_cold_retry_for_test(mailbox, claim, channel, name.into()).await;
                                if replaced {
                                    assert_eq!(result, Err(unsent("cold pane execution unavailable".into())));
                                }
                                return result;
                            }
                            match pump::submit_front(&mailbox, Some(claim), prepared, Arc::new(move || drive::wall_ms(channel)), leaf).await? {
                                Completion::Submitted => Ok(()),
                                other => Err(format!("{other:?}")),
                            }
                        })
                    })
            };
            let mut drive = owner_drive_for_test(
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
            drive::wake(drive.clone());
            await_within(passes.recv(), cap).await.unwrap();
            if wait {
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
                if expire {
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
                fs::write(&identity, "").unwrap();
                let verdict = await_within(read, cap).await.unwrap().verdict;
                if replaced {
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
            } else {
                assert_eq!(snapshot().await.unwrap()["head_injection"]["phase"], "unknown");
                drive::wake(drive);
                await_within(passes.recv(), cap).await.unwrap();
            }
            assert_eq!(count_notices(&snapshot().await.unwrap()), notices, "{name}");
        });
        if payloads > 0 {
            crate::services::claude_tui::input::submission::tests::wait("first Enter", || {
                keys("enters") > 0
            });
            assert_eq!(fs::read_to_string(pane.join("frame")).unwrap(), frame);
        }
        assert_eq!(keys("payloads"), payloads, "{name}");
        assert_eq!(keys("enters"), payloads, "{name}");
        let received = fs::read(pane.join("received")).unwrap_or_default();
        assert_eq!(
            received
                .windows(frame.len())
                .filter(|bytes| *bytes == frame.as_bytes())
                .count(),
            payloads,
            "{name}"
        );
        fs::remove_file(identity).unwrap();
        if uncertain {
            fs::remove_file(root.join("lost-enter")).unwrap();
        }
    }
}

/// A scripted busy Claude pane with `composer` typed in it and `chip` shown in its box instead.
fn drafted_pane(composer: &str, chip: Option<&str>) -> tempfile::TempDir {
    let root =
        std::path::Path::new(crate::runtime_layout::REPO_ROOT).join("target/busy-inject-tmp");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    let path = |name: &str| dir.path().join(name);
    std::fs::write(
        path("transcript.jsonl"),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n",
    )
    .unwrap();
    let script = busy_inject::FAKE_STASH_TUI
        .replace("@D@", &dir.path().display().to_string())
        .replace("@T@", &path("transcript.jsonl").display().to_string());
    std::fs::write(path("tmux"), script).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(path("tmux"), mode).unwrap();
    let border = format!("{}\n", "─".repeat(60));
    for (name, value) in [
        ("attached", "0"),
        ("last", "100"),
        ("width", "160"),
        ("height", "50"),
        (
            "head",
            "⏺ Working.\n\n✻ Thinking… (3s · esc to interrupt)\n",
        ),
        ("border", border.as_str()),
        ("prompt", "❯\u{00a0}"),
        ("footer", "  ⏵⏵ bypass permissions on\n"),
        ("composer", composer),
    ] {
        std::fs::write(path(name), value).unwrap();
    }
    if let Some(chip) = chip {
        std::fs::write(path("chip"), chip).unwrap();
    }
    dir
}

/// A draft beside an image chip, which C-s cannot be proven to keep, gets one paste, one Enter, no
/// C-s and one notice for its original; a parkable draft is parked and owes none.
#[test]
fn an_owned_paste_beside_an_unparkable_draft_notices_its_original_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    const DRAFT: &str = "half typed private words";
    let chip = format!("{DRAFT} [Image #1]");
    for (at, chip, keys, notices) in [
        (1, Some(chip.as_str()), vec!["paste", "Enter"], 1),
        (2, None, vec!["C-s", "paste", "Enter"], 0),
    ] {
        let dir = drafted_pane(DRAFT, chip);
        let session = format!("owned-draft-{at}");
        let raised = Arc::new(std::sync::Mutex::new(Vec::new()));
        let counted = raised.clone();
        let applied_at_notice = dir.path().join("applied");
        let nonce = busy_inject::fresh_nonce();
        let leaf = BusyClaude {
            probe_guard: None,
            operation: crate::services::claude_tui::host_input::BusyOperation::new_for_test(
                crate::services::claude_tui::host_input::InputTarget::legacy_tmux_for_test(
                    &session,
                ),
                crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
                    dir.path().join("tmux"),
                ),
                &busy_inject::TIMING,
                false,
                Arc::new(crate::services::provider::CancelToken::new()),
                None,
            )
            .expect("managed scripted operation"),
            session: session.clone(),
            transcript: dir.path().join("transcript.jsonl"),
            channel: 7_676_400 + at,
            source: "discord".into(),
            author: "200".into(),
            name: "ann".into(),
            nonce: nonce.clone(),
            text: "owned question".into(),
            draft_notice: Some(Box::new(move || {
                counted
                    .lock()
                    .unwrap()
                    .push(std::fs::read_to_string(applied_at_notice).unwrap());
            })),
        }
        .leaf();
        let frame = busy_inject::frame("discord", "200", "ann", &nonce, "owned question");
        assert_eq!(leaf(frame).unwrap(), Completion::Submitted, "{chip:?}");
        let applied = std::fs::read_to_string(dir.path().join("applied")).unwrap();
        assert_eq!(applied.lines().collect::<Vec<_>>(), keys, "{chip:?}");
        let raised = raised.lock().unwrap();
        assert_eq!(raised.len(), notices, "{chip:?}");
        assert!(raised.iter().all(|at_post| at_post == &applied), "{chip:?}");
    }
}

#[test]
fn a_pre_key_refusal_a_later_look_may_clear_is_held_not_retained() {
    use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
    let root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    for (channel, moved) in [(8_459_221, false), (8_459_222, true)] {
        warm_pre_key_hold(&runtime, channel, moved);
    }
    for (offset, reason, leaf, proven, permanent) in [
        (
            1,
            "preparation window ended",
            (|r| Ok(Completion::Refused(r))) as fn(String) -> Result<Completion, String>,
            true,
            false,
        ),
        (
            2,
            "writer_unbound",
            |r| Ok(Completion::NotSent(r)),
            true,
            false,
        ),
        (
            3,
            "owner_refused",
            |r| Ok(Completion::NotSent(r)),
            true,
            false,
        ),
        (
            4,
            "InvalidInput",
            |r| Ok(Completion::NotSent(r)),
            true,
            true,
        ),
        (5, "no proof", |r| Ok(Completion::NotSent(r)), false, false),
        // A vetoed leaf that also returns Err (cold source execution changed) still holds.
        (6, "cold source execution changed", Err, true, false),
    ] {
        let channel = 8_459_200 + offset;
        let _switch = owner_input::force_pre_key_hold_for_test(channel);
        let registry = ChannelMailboxRegistry::default();
        let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
        let result = runtime.block_on(async {
            v2_cold_fixture(
                &mailbox,
                root.path().join(format!("effect-{channel}.json")),
                json!({"nonce":format!("no-key-{channel}"),"provider":"claude",
                       "target":{"host":"herdr","owner":"fixture","root":"/test","execution_nonce":"boot"},
                       "source":{"kind":"pre_source","expected_session_id":null,
                                 "expected_transcript":null,"binding_watermark":null}}),
                "fixture original".into(),
                channel,
            )
            .await
            .unwrap();
            let result = run(
                &mailbox,
                Arc::new(|| 1_000),
                Box::new(move |_| {
                    if proven {
                        owner_input::vetoed(reason);
                    }
                    leaf(reason.into())
                }),
            )
            .await
            .unwrap();
            let snapshot = mailbox.v2_request(|slot| slot.as_ref().unwrap().json()).await.unwrap();
            (result, snapshot)
        });
        let (completion, snapshot) = result;
        if !proven {
            assert!(matches!(completion, Completion::WriteUncertain(_)));
            assert_eq!(snapshot["head_injection"]["phase"], "unknown");
        } else if permanent {
            assert_eq!(
                snapshot["retained_inputs"][0]["input"]["original"]["text"],
                "fixture original"
            );
        } else {
            assert_eq!(snapshot["items"][0]["text"], "fixture original");
            assert_eq!(snapshot["retained_inputs"], json!([]));
            assert_eq!(snapshot["readiness_holds"][0]["started_at_ms"], 1_000);
        }
    }
}

fn warm_pre_key_hold(runtime: &tokio::runtime::Runtime, channel: u64, moved: bool) {
    use crate::services::claude_tui::input::submission::tests::{ScriptedTmux, view};
    use crate::services::claude_tui::readiness::tests::{Rig, after_first_look, daemon_restart};
    use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
    use std::io::Write;
    use std::time::Duration;

    let _switch = owner_input::force_pre_key_hold_for_test(channel);
    let rig = Rig::new();
    rig.assistant("old answer");
    rig.terminal();
    daemon_restart(&rig.session);
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let attempt = json!({"nonce":format!("warm-{channel}"),"provider":"claude",
        "target":{"host":"tmux","owner":rig.session,
            "root":crate::services::tmux_common::current_tmux_owner_marker(),
            "execution_nonce":rig.ctx.execution_nonce},
        "source":{"kind":"pre_source","expected_session_id":null,
            "expected_transcript":null,"binding_watermark":null}});
    let queue = crate::config::runtime_root()
        .unwrap()
        .join(format!("runtime/warm-{channel}.json"));
    runtime
        .block_on(v2_cold_fixture(
            &mailbox,
            queue,
            attempt,
            "warm original".into(),
            channel,
        ))
        .unwrap();

    let move_source = moved.then(|| {
        let (path, native) = (rig.path.clone(), rig.ctx.expected_native_session_id.clone());
        after_first_look(&rig.session, move || {
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            writeln!(file, "{}", json!({"type":"ai-title","sessionId":native})).unwrap();
        })
    });
    let pane = busy_inject::Pane::with_program(
        &rig.session,
        crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
            "tmux".into(),
        ),
    )
    .unwrap();
    let send = idle_claude(
        pane,
        rig.session.clone(),
        channel,
        Arc::new(crate::services::provider::CancelToken::new()),
    );
    let leaf: Leaf = Box::new(move |frame| {
        let budget = Some(Duration::from_millis(900));
        crate::services::claude_tui::input::FOLLOWUP_TIMEOUT_FOR_TESTS
            .with(|slot| slot.set(budget));
        let result = send(frame);
        crate::services::claude_tui::input::FOLLOWUP_TIMEOUT_FOR_TESTS.with(|slot| slot.set(None));
        result
    });
    let result = runtime
        .block_on(run(&mailbox, Arc::new(|| 10_000), leaf))
        .unwrap();
    if let Some(move_source) = move_source {
        crate::test_support::wait::join_within(move_source, crate::test_support::wait::WAIT_CAP);
    }
    let cause = if moved { "Refused" } else { "Retained" };
    assert!(matches!(result, Completion::NotSent(reason) if reason.contains(cause)));
    assert!(tmux.sends().is_empty());
    let snapshot = runtime
        .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
        .unwrap();
    assert_eq!(snapshot["items"][0]["text"], "warm original");
    assert_eq!(snapshot["readiness_holds"][0]["started_at_ms"], 10_000);
    assert_eq!(snapshot["retained_inputs"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirmed_external_claude_turn_keeps_the_front_until_one_submission() {
    for (channel, staged) in [(8_323_001, false), (8_323_002, true)] {
        external_turn_keeps_front(channel, staged).await;
    }
}

async fn external_turn_keeps_front(channel: u64, staged: bool) {
    use super::super::drive::{self, Drive, Front};
    use super::super::held_watch;
    use crate::services::claude_tui::input::submission::tests::{ScriptedTmux, view};
    use crate::services::claude_tui::readiness::tests::Rig;
    use adk_test_support::test_support::wait::await_within;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    const MESSAGE: u64 = 8_000_000_000_008_323;
    const TEXT: &str = "original queued during a direct terminal turn";
    const TICKET: &str = "external-turn-original";
    const START: u64 = 1_000;
    const PAST_DUE: u64 = 11_001;
    const PAST_CAP: u64 = 1_000_000;

    let root = crate::config::TestRuntimeRootGuard::new();
    let _policy = staged.then(|| owner_input::force_pre_key_hold_for_test(channel));
    let rig = Rig::new();
    rig.assistant("external turn still running");
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    tmux.enable_pinned_input();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    mailbox
        .v2_adopt(
            root.path().join("runtime/claude-external-turn.json"),
            "claude-external-turn".into(),
        )
        .await
        .unwrap();
    let original = serde_json::from_value(json!({
        "author_id":7, "channel_id":channel, "message_id":MESSAGE,
        "source_message_ids":[MESSAGE], "queued_generation":1, "text":TEXT,
    }))
    .unwrap();
    mailbox
        .v2_admit_ticket(original, TICKET.into())
        .await
        .unwrap();
    assert_eq!(owner_input::pre_key_hold_enabled(channel), staged);
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            owner.hold_readiness(&front, "idle_evidence_pending", START)?;
            Ok(front)
        })
        .await
        .unwrap();
    assert_eq!(front.0.as_deref(), Some(TICKET));

    let pane = busy_inject::Pane::with_program(
        &rig.session,
        crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
            "tmux".into(),
        ),
    )
    .unwrap();
    let clock = Arc::new(AtomicU64::new(START));
    let (settled, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let drive = Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel,
        notice: None,
        settled: Some(Arc::new(move || {
            let _ = settled.send(());
            Box::pin(async {})
        })),
        handoff: {
            let (mailbox, session, nonce, root, clock) = (
                mailbox.clone(),
                rig.session.clone(),
                rig.ctx.execution_nonce.clone(),
                rig.ctx.owner_runtime_root.clone(),
                clock.clone(),
            );
            Arc::new(move |front: Front| {
                let mailbox = mailbox.clone();
                let clock = clock.clone();
                let prepared = PreparedPayload {
                    frame: front.1.text.clone(),
                    sources: vec![],
                    attempt: json!({
                        "nonce": uuid::Uuid::new_v4().simple().to_string(), "provider":"claude",
                        "target":{"host":"tmux", "owner":session, "execution_nonce":nonce,
                            "root":root},
                        "source":{"kind":"pre_source", "expected_session_id":null,
                            "expected_transcript":null, "binding_watermark":null},
                    }),
                };
                let send = idle_claude(
                    pane.clone(),
                    session.clone(),
                    channel,
                    Arc::new(crate::services::provider::CancelToken::new()),
                );
                let leaf: Leaf = Box::new(move |frame| {
                    use crate::services::claude_tui::input::FOLLOWUP_TIMEOUT_FOR_TESTS;
                    FOLLOWUP_TIMEOUT_FOR_TESTS.with(|slot| {
                        let previous = slot.replace(Some(Duration::from_millis(250)));
                        let result = send(frame);
                        slot.set(previous);
                        result
                    })
                });
                Box::pin(async move {
                    let claim = drive::claim_turn(&mailbox, front.1.message_id, &front).await?;
                    let claim = claim.ok_or("front not granted")?;
                    match pump::submit_front(
                        &mailbox,
                        Some(claim),
                        prepared,
                        Arc::new(move || clock.load(Ordering::SeqCst)),
                        leaf,
                    )
                    .await?
                    {
                        Completion::Submitted => Ok(()),
                        other => Err(format!("{other:?}")),
                    }
                })
            })
        },
    });
    drive::test_clock::pin(channel, START);
    drive::wake(drive.clone());
    let wait_cap = Duration::from_secs(8);
    await_within(passes.recv(), wait_cap).await.unwrap();

    if staged {
        // Two consecutive unproven looks start a clock under the staged policy.
        for _ in 0..2 {
            let (_, observed) = held_watch::watch_observed(drive.clone(), MESSAGE);
            await_within(observed, wait_cap).await.unwrap();
        }
    }
    let elapsed = if staged { PAST_CAP } else { PAST_DUE };
    clock.store(elapsed, Ordering::SeqCst);
    let (kept, snapshot) = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            owner.tick(elapsed)?;
            Ok((owner.front(), owner.json()?))
        })
        .await
        .unwrap();
    assert!(tmux.sends().is_empty());
    assert_eq!(snapshot["retained_inputs"], json!([]));
    assert_eq!(
        kept.as_ref()
            .map(|kept| (&kept.0, kept.1.message_id, &kept.1.text)),
        Some((&front.0, MESSAGE, &front.1.text)),
        "the external turn must keep the original ticket at {elapsed}: {snapshot}",
    );

    rig.terminal();
    await_within(passes.recv(), wait_cap).await.unwrap();
    let snapshot = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(snapshot["items"], json!([]), "{snapshot}");
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    assert_eq!(tmux.body(), TEXT);
}

// Under the staged policy a refusal a later look may clear holds its original past the hold's due,
// a person's screen ends that episode, and the next grant starts one its first reserve records.
#[test]
fn a_held_original_outlives_its_due_and_a_turn_wait_ends_its_episode() {
    use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
    let root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let channel = 8_459_231;
    let _switch = owner_input::force_pre_key_hold_for_test(channel);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let attempt = |nonce: String| {
        json!({"nonce":nonce,"provider":"claude",
               "target":{"host":"herdr","owner":"fixture","root":"/test","execution_nonce":"boot"},
               "source":{"kind":"pre_source","expected_session_id":null,
                         "expected_transcript":null,"binding_watermark":null}})
    };
    const WINDOW: &str = "preparation window ended";
    let rows: [(u64, &str, fn(String) -> Completion, usize); 4] = [
        (1_000, WINDOW, Completion::Refused, 1),
        (700_000, WINDOW, Completion::Refused, 1),
        (700_001, MODAL, Completion::Held, 0),
        (700_002, WINDOW, Completion::Refused, 1),
    ];
    runtime.block_on(async {
        let path = root.path().join(format!("effect-{channel}.json"));
        let first = attempt("first".into());
        v2_cold_fixture(&mailbox, path, first, "fixture original".into(), channel)
            .await
            .unwrap();
        for (row, (now, reason, leaf, holds)) in rows.into_iter().enumerate() {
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
                Ok(leaf(reason.into()))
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
                // A person's screen ended the episode: no delay notice is due or claimed after it.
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
