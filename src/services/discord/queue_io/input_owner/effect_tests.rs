use super::*;
use crate::services::discord::queue_io::input_owner::pump;
use crate::services::session_host;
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_workspace_trust_key_held_by_tmux_keeps_original_custody() {
    use crate::services::claude_tui::readiness::tests::Rig;
    use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;

    const CHANNEL: u64 = 8_653_001;
    const ATTEMPT: &str = "workspace-trust-first-key";
    let root = crate::config::TestRuntimeRootGuard::new();
    let _policy = owner_input::force_pre_key_hold_for_test(CHANNEL);
    let rig = Rig::new();
    let tmux = Fixture::after_shared_test_env_lock();
    let pane = tmux.session_with_screen(
        &rig.session,
        &format!(
            "Accessing workspace:\r\n\r\n{}/trust-fixture\r\n\r\nQuick safety check\r\n\r\n❯ No, exit\r\n  Yes, I trust this folder\r\n\r\nEnter to confirm · Esc to cancel\r\n",
            dirs::home_dir().unwrap().display()
        ),
    );
    let replacement = tmux.tmux(&[
        "split-window",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &pane,
        &tmux.receiver("replacement"),
    ]);
    let result_file = tmux.root.path().join("trust-key-result");
    tmux.prepend_shim_commands(&format!(
        r#"if [ "$2" = if-shell ]; then
  "$0" select-pane -t '{replacement}' || exit $?
  result=$('{real}' -L '{socket}' "$@") || exit $?
  printf '%s\n' "$result" | tee '{result_file}'
  exit
fi"#,
        real = tmux.real.display().to_string().replace('\'', "'\\''"),
        socket = tmux.socket,
        result_file = result_file.display(),
    ));

    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(CHANNEL));
    v2_cold_fixture(
        &mailbox,
        root.path().join("runtime/workspace-trust.json"),
        json!({"nonce":ATTEMPT,"provider":"claude",
            "target":{"host":"tmux","owner":rig.session,"root":rig.ctx.owner_runtime_root,
                      "execution_nonce":rig.ctx.execution_nonce},
            "source":{"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}}),
        "original waiting for workspace trust".into(),
        CHANNEL,
    )
    .await
    .unwrap();
    let before = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    let leaf = cold_claude(
        rig.session.clone(),
        rig.path.display().to_string(),
        0,
        Arc::default(),
    );
    let inspect = mailbox.clone();
    let completion = run(
        &mailbox,
        Arc::new(|| 10_000),
        Box::new(move |frame| {
            let result = leaf(frame);
            let bootstrapping = tokio::runtime::Handle::current().block_on(
                inspect.v2_request(|slot| Ok(slot.as_ref().unwrap().bootstrapping(ATTEMPT))),
            )?;
            assert!(bootstrapping, "payload-start must not have run");
            result
        }),
    )
    .await
    .unwrap();

    assert_eq!(
        std::fs::read_to_string(result_file)
            .unwrap_or_else(|error| panic!(
                "tmux never evaluated the startup key: {error}; {completion:?}"
            ))
            .trim(),
        "PINNED_KEY_HELD"
    );
    for receiver in [rig.session.as_str(), "replacement"] {
        assert!(
            std::fs::read(tmux.root.path().join(receiver).join("received"))
                .unwrap_or_default()
                .is_empty(),
            "{receiver} received a key"
        );
    }
    // Only a matching NotSentProof lets run settle the attempt as NotSent.
    assert!(
        matches!(completion, Completion::NotSent(_)),
        "{completion:?}"
    );
    let after = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert!(after["head_injection"].is_null(), "{after}");
    assert_eq!(after["items"], before["items"]);
    assert_eq!(after["items"][0], before["head_injection"]["original"]);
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
        let expected = match chip {
            None => Completion::Submitted,
            Some(_) => Completion::WriteUncertain("contaminated_submit".into()),
        };
        assert_eq!(leaf(frame).unwrap(), expected, "{chip:?}");
        let captures = std::fs::read_to_string(dir.path().join("cap.n")).unwrap();
        assert_eq!(captures.trim(), "1", "{chip:?}");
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
    for (offset, reason, cause, leaf, proven, permanent) in [
        (
            1,
            "preparation window ended",
            Cause::Other,
            (|r| Ok(Completion::Refused(r))) as fn(NoKey) -> Result<Completion, String>,
            true,
            false,
        ),
        (
            2,
            "writer_unbound",
            Cause::Other,
            |r| Ok(Completion::NotSent(r)),
            true,
            false,
        ),
        (
            3,
            "owner_refused",
            Cause::OwnerRefused,
            |r| Ok(Completion::NotSent(r)),
            true,
            false,
        ),
        (
            4,
            "InvalidInput",
            Cause::Other,
            |r| Ok(Completion::NotSent(r)),
            true,
            true,
        ),
        (
            5,
            "no proof",
            Cause::Other,
            |r| Ok(Completion::NotSent(r)),
            false,
            false,
        ),
        // A vetoed leaf that also returns Err (cold source execution changed) still holds.
        (
            6,
            "cold source execution changed",
            Cause::Other,
            |reason| Err(reason.to_string()),
            true,
            false,
        ),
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
                    leaf(NoKey::new(cause, reason))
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
            "root":session_host::current_tmux_owner_marker(),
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
    let pane = busy_inject::BusyTarget::with_program(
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
    assert!(matches!(result, Completion::NotSent(reason) if reason.as_str().contains(cause)));
    assert!(tmux.sends().is_empty());
    let snapshot = runtime
        .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
        .unwrap();
    assert_eq!(snapshot["items"][0]["text"], "warm original");
    assert_eq!(snapshot["readiness_holds"][0]["started_at_ms"], 10_000);
    assert_eq!(snapshot["retained_inputs"], json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_behind_a_running_claude_turn_goes_into_that_turn_at_once() {
    for (channel, staged) in [(8_323_001, false), (8_323_002, true)] {
        running_turn_takes_input_at_once(channel, staged, 11_001).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_claude_turn_keeps_input_across_the_idle_deadline() {
    for (channel, staged) in [(8_323_003, false), (8_323_004, true)] {
        running_turn_takes_input_at_once(channel, staged, 9_500).await;
    }
}

async fn running_turn_takes_input_at_once(channel: u64, staged: bool, now: u64) {
    use super::super::drive::{self, Drive, Front};
    use crate::services::claude_tui::input::submission::tests::{ScriptedTmux, view};
    use crate::services::claude_tui::readiness::tests::Rig;
    use adk_test_support::test_support::wait::await_within;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    const MESSAGE: u64 = 8_000_000_000_008_323;
    const TEXT: &str = "original queued during a direct terminal turn";
    const TICKET: &str = "external-turn-original";
    const START: u64 = 1_000;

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
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let front = owner.front().unwrap();
            owner
                .hold_readiness(&front, "idle_evidence_pending", START)
                .map(drop)
        })
        .await
        .unwrap();

    let pane = busy_inject::BusyTarget::with_program(
        &rig.session,
        crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
            "tmux".into(),
        ),
    )
    .unwrap();

    let first = Arc::new(AtomicBool::new(true));
    let routed_busy = Arc::new(std::sync::Mutex::new(Vec::new()));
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
            let (mailbox, session, nonce, root) = (
                mailbox.clone(),
                rig.session.clone(),
                rig.ctx.execution_nonce.clone(),
                rig.ctx.owner_runtime_root.clone(),
            );
            let (first, routed_busy) = (first.clone(), routed_busy.clone());
            Arc::new(move |front: Front| {
                let mailbox = mailbox.clone();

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
                let leaf: Leaf = if first.swap(false, Ordering::SeqCst) {
                    let send = idle_claude(
                        pane.clone(),
                        session.clone(),
                        channel,
                        Arc::new(crate::services::provider::CancelToken::new()),
                    );
                    Box::new(move |frame| {
                        use crate::services::claude_tui::input::FOLLOWUP_TIMEOUT_FOR_TESTS;
                        FOLLOWUP_TIMEOUT_FOR_TESTS.with(|slot| {
                            let previous = slot.replace(Some(Duration::from_secs(30)));
                            let result = send(frame);
                            slot.set(previous);
                            result
                        })
                    })
                } else {
                    let running = crate::services::claude_tui::readiness::running_turn(&session);
                    let delivered = routed_busy.clone();
                    Box::new(move |frame| {
                        if running.is_some() {
                            delivered.lock().unwrap().push(frame);
                        }
                        Ok(Completion::Submitted)
                    })
                };
                Box::pin(async move {
                    let claim = drive::claim_turn(&mailbox, front.1.message_id, &front).await?;
                    let claim = claim.ok_or("front not granted")?;
                    let outcome = pump::submit_front(
                        &mailbox,
                        Some(claim),
                        prepared,
                        Arc::new(move || now),
                        leaf,
                    )
                    .await?;
                    if matches!(outcome, Completion::NotSent(_)) {
                        mailbox
                            .v2_request(|slot| slot.as_mut().unwrap().tick(11_001))
                            .await?;
                    }
                    outcome.for_handoff()
                })
            })
        },
    });
    drive::test_clock::pin(channel, START);
    drive::wake(drive.clone());
    await_within(passes.recv(), Duration::from_secs(8))
        .await
        .unwrap();
    assert_eq!(
        *routed_busy.lock().unwrap(),
        [TEXT],
        "routed into the running turn"
    );
    assert!(
        tmux.sends().is_empty(),
        "no idle paste into the running turn"
    );
    let snapshot = mailbox
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(snapshot["items"], json!([]), "{snapshot}");
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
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
    let rows: [(u64, &str, Cause, fn(NoKey) -> Completion, usize); 4] = [
        (1_000, WINDOW, Cause::Other, Completion::Refused, 1),
        (700_000, WINDOW, Cause::Other, Completion::Refused, 1),
        (700_001, MODAL, Cause::Modal, Completion::Held, 0),
        (700_002, WINDOW, Cause::Other, Completion::Refused, 1),
    ];
    runtime.block_on(async {
        let path = root.path().join(format!("effect-{channel}.json"));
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

    let failed = Completion::Failed("the draft could not be parked".into())
        .for_handoff()
        .unwrap_err();
    assert_eq!(failed.proof(), Refusal::BeforeContent);
    assert!(failed.proof().surely_unsent());
    assert!(!failed.proof().no_key());
    assert_eq!(Hold::from_refusal(failed.proof()), None);
    assert_eq!(failed.as_str(), "Failed(\"the draft could not be parked\")");
}

#[test]
fn claude_busy_waiting_for_the_modal_uses_the_dialog_hold() {
    use super::super::ingress::Hold;
    use crate::services::claude_tui::host_input::{BusyOperation, InputRefusal, InputTarget};
    use crate::services::claude_tui::readiness::WaitCause;

    let operation = BusyOperation::new_for_test(
        InputTarget::Refused(InputRefusal::Waits(WaitCause::Modal)),
        std::path::PathBuf::new(),
        &busy_inject::TIMING,
        false,
        Arc::new(crate::services::provider::CancelToken::new()),
        None,
    )
    .unwrap();
    let leaf = BusyClaude {
        operation,
        probe_guard: None,
        session: "busy-dialog".into(),
        transcript: std::path::PathBuf::new(),
        channel: 8_459_232,
        source: "discord".into(),
        author: "7".into(),
        name: "tester".into(),
        nonce: "busy-dialog".into(),
        text: "input".into(),
        draft_notice: None,
    }
    .leaf();
    let frame = busy_inject::frame("discord", "7", "tester", "busy-dialog", "input");
    let refusal = leaf(frame).unwrap().for_handoff().unwrap_err();
    assert_eq!(Hold::from_refusal(refusal.proof()), Some(Hold::Dialog));
    assert_eq!(
        refusal.as_str(),
        "NotSent(\"input_target_refused: Waits(Modal)\")"
    );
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

    let dialog = Failure::veto(NoKey::new(Cause::Dialog, "unrelated display text"));
    assert_eq!(Hold::from_refusal(dialog.proof()), Some(Hold::Dialog));
    let opaque = Failure::before_key("input_target_refused: Waits(Modal)");
    assert_eq!(Hold::from_refusal(opaque.proof()), None);
}
