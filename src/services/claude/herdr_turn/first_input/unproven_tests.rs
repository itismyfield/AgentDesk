//! A first input whose quiet idle source proves no boundary ends retained with a resend ask; one
//! that saw the session's own turn waits for its end, as a running turn does.
use crate::services::claude::herdr_turn::{Attached, composer, write_for_test};
use crate::services::claude_tui::guarded_outcome;
use crate::services::claude_tui::{hook_server::HookEventKind, readiness};
use crate::services::discord::health::turn_deliver::inject::first_input::pg_tests::v2_cold_fixture;
use crate::services::discord::queue_io::retained_notice;
use crate::services::discord::{
    owner_effect_for_test as effect, owner_held_watch_for_test as held_watch,
};
use crate::services::krx_claude_tests::claude_herdr_first_input::{NONCE, bound_target};
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding, binding_context};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    /// Resumed and idle, then the daemon restarts and attaches the same transcript again; the
    /// launch is no older than this run, so only its own Start could admit it.
    Restarted,
    /// The same, launched before the restart: its last hard terminal admits the input.
    RestartedOld,
    /// A fresh launch whose SessionStart the ledger refused.
    StartRefused,
    /// Restarted like the first, over a turn the transcript shows still running.
    Running,
    /// Restarted like the first, keeping the start record its accepted resume left.
    Recorded,
    /// A continuing turn's summary arrives after the restart lost its hook's volatile latch.
    Continuing,
    /// Restarted like the first; one metadata row lands while the input waits.
    Moved,
    /// The same wait, but what lands is a turn the idle-looking screen does not show.
    MovedRunning,
    /// The same wait; a continuation fence closes over the metadata row.
    MovedFenced,
    /// The same wait and metadata row under a screen that shows a turn.
    MovedBusy,
    /// An idle transcript never moves, but the pane still shows its own turn.
    QuietBusy,
}
use Case::{Moved, MovedBusy, MovedFenced, MovedRunning};

// The resumed cases restart without the start record a resume accepted before its build lacks.
#[test]
fn an_idle_source_that_proves_nothing_ends_retained_and_a_running_one_waits() {
    owner_outcome(&[
        (Case::Restarted, 816_101u64),
        (Case::RestartedOld, 816_104),
        (Case::StartRefused, 816_102),
        (Case::Running, 816_103),
    ]);
}

#[test]
fn a_restarted_resume_with_its_recorded_start_takes_its_input_once() {
    owner_outcome(&[(Case::Recorded, 816_105)]);
}

#[test]
fn a_restarted_idle_source_retains_with_one_resend_notice_pg() {
    owner_outcome(&[(Case::Restarted, 816_106)]);
}

#[test]
fn a_restart_during_a_continuing_turn_holds_the_front_and_delivers_after_it() {
    owner_outcome(&[(Case::Continuing, 816_107)]);
}

#[test]
fn a_wait_whose_transcript_moved_holds_across_a_restart_and_delivers_after_the_turn() {
    owner_outcome(&[(Moved, 821_711)]);
}

#[test]
fn a_moved_transcript_under_a_turn_a_fence_or_a_busy_screen_keeps_the_front_waiting() {
    owner_outcome(&[
        (MovedRunning, 821_712),
        (MovedFenced, 821_713),
        (MovedBusy, 821_714),
    ]);
}

#[test]
fn a_herdr_unproven_refusal_is_a_timed_hold_not_its_own_turn() {
    owner_outcome_with_pre_key_hold(&[(Moved, 8_459_211), (Case::QuietBusy, 8_459_212)], true);
}

fn owner_outcome(cases: &[(Case, u64)]) {
    owner_outcome_with_pre_key_hold(cases, false);
}

fn owner_outcome_with_pre_key_hold(cases: &[(Case, u64)], enabled: bool) {
    for &(case, channel) in cases {
        let _switch = enabled.then(|| {
            crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel)
        });
        let env_guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        // Keep shared binding resets out of this readiness observation.
        let dedupe_guard = tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let root = tempfile::tempdir().unwrap();
        let root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        readiness::initialize();
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let logical = format!("i8161-unproven-{}", uuid::Uuid::new_v4().simple());
        let native = uuid::Uuid::new_v4().to_string();
        let projects = root.path().join("projects");
        let path = projects.join("workspace").join(format!("{native}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // The earlier run's history predates every launch here.
        let old = chrono::Utc::now() - chrono::Duration::hours(8);
        let rows = |rows: &[Value]| {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            for row in rows {
                let mut row = row.clone();
                row["sessionId"] = json!(native);
                writeln!(file, "{row}").unwrap();
            }
        };
        let asked = json!({"type":"user","timestamp":old,"message":{"role":"user","content":"earlier prompt"}});
        let said = json!({"type":"assistant","timestamp":old,"message":{"role":"assistant","content":[{"type":"text","text":"earlier answer"}]}});
        match case {
            Case::Running => rows(&[asked.clone(), said.clone()]),
            Case::StartRefused => (),
            _ => rows(&[
                asked.clone(),
                said.clone(),
                json!({"type":"system","subtype":"turn_duration","timestamp":old}),
                json!({"type":"last-prompt"}),
            ]),
        }
        if case == Case::RestartedOld {
            // The tail a day-idle Claude 2.1.330+ leaves after its turn.
            rows(&[
                json!({"type":"data-flow-records","records":[{"response_id":"r1"}],"v":1}),
                json!({"type":"system","subtype":"away_summary","content":"recap","timestamp":old}),
            ]);
        }
        let moves = matches!(case, Moved | MovedRunning | MovedFenced | MovedBusy);
        let resumed = case != Case::StartRefused;
        let context: binding_context::BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","execution_nonce":NONCE,
            "created_at":if case == Case::RestartedOld { old + chrono::Duration::hours(1) } else { chrono::Utc::now() },
            "tmux_session":logical,"channel_id":1,"owner_runtime_root":"test","host":null,
            "expected_native_session_id":native,
            "launch_mode":if resumed { "resume" } else { "fresh" },"provider_root":projects
        }))
        .unwrap();
        let launch = binding_context::PreparedIncarnation::create(context.clone()).unwrap();
        rig.run_provider(&launch.path, false);
        for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
            let marker = crate::services::tmux_common::session_temp_path(&logical, marker);
            std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, value).unwrap();
        }
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        // A start published before its launch was created is refused, as one lost would be.
        let published = match resumed {
            true => chrono::Utc::now(),
            false => old,
        };
        readiness::note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &logical,
            &json!({"session_id":native,"transcript_path":path,
                "source":if resumed { "resume" } else { "startup" }}),
            Some(&context),
            Some(published),
            false,
        );
        let attach = || {
            tui_prompt_dedupe::register_tmux_runtime_binding(
                &logical,
                TuiRuntimeBinding {
                    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: Some(native.clone()),
                    last_offset: 0,
                    relay_last_offset: None,
                },
            )
        };
        attach();
        if resumed {
            assert!(
                readiness::observe(&logical, Some(&path)).is_some() || case == Case::Running,
                "{case:?}: the resumed start admits its first input before the restart"
            );
            if case == Case::Continuing {
                rows(&[
                    json!({"type":"user","timestamp":chrono::Utc::now(),"message":{"role":"user","content":"current prompt"}}),
                    json!({"type":"assistant","timestamp":chrono::Utc::now(),"message":{"role":"assistant","content":[{"type":"text","text":"still continuing"}]}}),
                ]);
                assert!(readiness::observe(&logical, Some(&path)).is_none());
            }
            tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
            if !matches!(case, Case::Recorded | Case::Continuing) {
                readiness::test_support::lose_resume_record(NONCE);
            }
            readiness::test_support::daemon_restart(&logical);
            attach();
            if case == Case::Continuing {
                // This ledger belongs to the restarted daemon; the earlier Stop's latch is gone.
                rows(&[json!({"type":"system","subtype":"stop_hook_summary",
                    "hookCount":1,"hookErrors":[],"hookAdditionalContext":["continue"],
                    "preventedContinuation":false,"hasOutput":true})]);
                assert_eq!(
                    crate::services::claude_tui::transcript_tail::observe_transcript_turn_state(
                        &path
                    ),
                    crate::services::tui_turn_state::TuiTurnState::Idle
                );
                assert!(readiness::observe_restored(&logical, Some(&path)).is_none());
            }
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .on_thread_start(rig.thread_installer(NODE, KEY, rig.socket(), SESSION))
            .enable_all()
            .build()
            .unwrap();
        let entered = runtime.enter();
        let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
        let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
        let socket = rig.socket().display().to_string();
        let attempt = json!({"nonce":format!("unproven-{channel}"),"provider":"claude",
            "target":{"host":"herdr","owner":logical,"root":socket,"execution_nonce":NONCE},
            "source":{"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}});
        let queue = crate::config::runtime_root().unwrap();
        let queue = queue.join(format!(
            "runtime/discord_pending_queue/moved/{channel}.json"
        ));
        let fixture = match case {
            Moved => runtime.block_on(merged_unit(
                &mailbox,
                queue.clone(),
                attempt.clone(),
                channel,
            )),
            _ => runtime.block_on(v2_cold_fixture(
                &mailbox,
                root.path().join("unproven.json"),
                attempt.clone(),
                "one original".into(),
                channel,
            )),
        };
        fixture.unwrap();
        let border = "─".repeat(52);
        rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,
            "source":"recent_unwrapped","text":format!("✻ Baked for 2s\n\n{border}\n❯ \n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"),
            "revision":1,"truncated":false}}));
        if case == Case::Continuing {
            rig.answer(
                "pane.read",
                json!({"type":"pane_read","read":{"pane_id":PANE,
                "source":"recent_unwrapped","text":"✻ Working… (esc to interrupt)",
                "revision":2,"truncated":false}}),
            );
        }
        if matches!(case, MovedBusy | Case::QuietBusy) {
            rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,
                "source":"recent_unwrapped","text":format!("✻ Thinking… (3s · esc to interrupt)\n\n{border}\n❯ \n{border}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"),
                "revision":2,"truncated":false}}));
        }
        // What lands inside the wait, after it kept its Stamp.
        let moved = moves.then(|| {
            let (path, native, logical) = (path.clone(), native.clone(), logical.clone());
            let (context, asked, said) = (context.clone(), asked.clone(), said.clone());
            readiness::test_support::after_first_look(&logical.clone(), move || {
                use std::io::Write;
                if case == MovedFenced {
                    readiness::note_hook(
                        "claude",
                        &HookEventKind::Stop,
                        &logical,
                        &json!({"session_id":native,"transcript_path":path}),
                        Some(&context),
                        Some(chrono::Utc::now()),
                        true,
                    );
                }
                let landed = match case {
                    MovedRunning => vec![asked, said],
                    _ => vec![json!({"type":"ai-title"})],
                };
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                for mut row in landed {
                    row["sessionId"] = json!(native);
                    writeln!(file, "{row}").unwrap();
                }
            })
        });
        let (_, target) = bound_target(&rig, &logical, 1);
        let attached = Attached::for_test(
            NONCE.into(),
            native.clone(),
            path.clone(),
            target,
            true,
            false,
            None,
        );
        let session = logical.clone();
        let leaf = effect::created(
            Box::new(move |frame: String| {
                // The readiness budget runs out on the leaf's own thread.
                let budget = Some(Duration::from_millis(if moves { 900 } else { 450 }));
                composer::READY_WAIT_FOR_TESTS.with(|wait| wait.set(budget));
                let result = guarded_outcome::capture_preparation(|| {
                    let (sender, receiver) = std::sync::mpsc::channel();
                    let result =
                        write_for_test(&session, None, attached, &frame, &sender, None).map(drop);
                    drop(receiver);
                    result
                });
                composer::READY_WAIT_FOR_TESTS.with(|wait| wait.set(None));
                result
            }),
            Some(format!("{socket}#{PANE}")),
        );
        let result = runtime
            .block_on(effect::run(&mailbox, Arc::new(|| 10_000), leaf))
            .unwrap();
        if let Some(moved) = moved {
            adk_test_support::test_support::wait::join_within(
                moved,
                adk_test_support::test_support::wait::WAIT_CAP,
            );
        }
        let read = || {
            runtime
                .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
                .unwrap()
        };
        if matches!(case, Case::Recorded | Case::RestartedOld) {
            assert_eq!(result, effect::Completion::Submitted, "{case:?}");
            let sends = rig.sends();
            let pasted = sends
                .iter()
                .filter(|s| s["text"].as_str() == Some("\u{1b}[200~one original\u{1b}[201~"));
            assert_eq!((sends.len(), pasted.count()), (2, 1), "{sends:?}");
            let snapshot = read();
            assert!(snapshot["items"].as_array().unwrap().is_empty());
            assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
            drop(entered);
            tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
            continue;
        }
        assert!(
            matches!(result, effect::Completion::NotSent(_)),
            "{case:?}: {result:?}"
        );
        assert!(rig.sends().is_empty(), "{case:?}: no key reaches the pane");
        let snapshot = read();
        assert!(snapshot["head_injection"].is_null(), "{case:?}: {snapshot}");
        let (items, retained) = (
            snapshot["items"].as_array().unwrap(),
            snapshot["retained_inputs"].as_array().unwrap(),
        );
        if enabled {
            assert_eq!(items.len(), if case == Moved { 2 } else { 1 });
            assert!(retained.is_empty());
            let hold_count = snapshot["readiness_holds"].as_array().map_or(0, Vec::len);
            assert_eq!(hold_count, usize::from(case == Moved), "{case:?}");
            if case == Moved {
                assert_eq!(
                    snapshot["readiness_holds"][0]["members"]
                        .as_array()
                        .unwrap()
                        .len(),
                    2
                );
            }
            tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
            continue;
        }
        if matches!(case, Case::Running | MovedRunning | MovedFenced | MovedBusy)
            || matches!(case, Case::Continuing | Moved)
        {
            let unit = if case == Moved { 2 } else { 1 };
            assert_eq!(items.len(), unit, "{case:?}: the original stays in front");
            assert!(retained.is_empty(), "{case:?}: nothing is retained");
            let refused = snapshot["refused_inputs"].as_array().map_or(0, Vec::len);
            assert_eq!(refused, 0, "{case:?}: nothing is refused");
            assert!(held_watch::armed(channel), "{case:?}: its watch is left");
            if matches!(case, Case::Continuing | Moved) {
                let (_, target) = bound_target(&rig, &logical, 1);
                let second = Attached::for_test(
                    NONCE.into(),
                    native.clone(),
                    path.clone(),
                    target,
                    true,
                    false,
                    None,
                );
                let (mailbox, _registry) = match case {
                    Moved => {
                        drop((mailbox, registry));
                        runtime.block_on(restarted(queue, channel, unit))
                    }
                    _ => (mailbox, registry),
                };
                // The own turn ends after the restart's first look: its Stop proves the source.
                readiness::test_support::daemon_restart(&logical);
                assert!(readiness::observe(&logical, Some(&path)).is_none());
                let at = chrono::Utc::now();
                rows(&[
                    json!({"type":"assistant","timestamp":at,"message":{"role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
                    json!({"type":"system","subtype":"turn_duration","timestamp":at}),
                ]);
                rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,
                    "source":"recent_unwrapped","text":format!("✻ Baked for 2s\n\n{border}\n❯ \n{border}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"),
                    "revision":3,"truncated":false}}));
                let session = logical.clone();
                let again = (channel, attempt.clone(), case == Moved);
                let result = runtime.block_on(delivered(&mailbox, again, move |frame| {
                    let (sender, _receiver) = std::sync::mpsc::channel();
                    write_for_test(&session, None, second, &frame, &sender, None).map(drop)
                }));
                assert_eq!(result, effect::Completion::Submitted, "{case:?}");
                assert_eq!(rig.sends().len(), 2, "{case:?}: one paste and one Enter");
                let left =
                    runtime.block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()));
                assert_eq!(left.unwrap()["items"], json!([]), "{case:?}");
            }
        } else {
            assert!(items.is_empty(), "{case:?}: the front is released");
            assert_eq!(retained.len(), 1, "{case:?}: {snapshot}");
            let entry = &retained[0];
            assert_eq!(entry["input"]["original"]["text"], "one original");
            assert_eq!(entry["disposition"], "known_not_sent", "{case:?}");
            assert_eq!(
                entry["notice"],
                json!({"kind":"retained_retry_required","enqueued":false}),
                "{case:?}: one resend ask is owed"
            );
            assert!(!held_watch::armed(channel), "{case:?}: no look resends it");
            // Only the `_pg` test's channel checks the actual outbox enqueue.
            let notice_db = (channel == 816_106).then(|| {
                runtime.block_on(async {
                    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
                    let pool = db.connect_and_migrate().await;
                    let namespace = snapshot["namespace"].as_str().unwrap();
                    let first =
                        retained_notice::enqueue(&pool, "claude", channel, namespace, entry)
                            .await
                            .unwrap();
                    let repeated =
                        retained_notice::enqueue(&pool, "claude", channel, namespace, entry)
                            .await
                            .unwrap();
                    assert_eq!(
                        first, repeated,
                        "replaying an owed notice keeps its identity"
                    );
                    let posts: Vec<(String, String)> = sqlx::query_as(
                        "SELECT source, content FROM message_outbox WHERE target = $1 ORDER BY id",
                    )
                    .bind(format!("channel:{channel}"))
                    .fetch_all(&pool)
                    .await
                    .unwrap();
                    assert_eq!(
                        posts.len(),
                        1,
                        "one retained original owes one actual notice: {posts:?}"
                    );
                    assert_eq!(posts[0].0, "retained_input_notice");
                    assert!(posts[0].1.contains("필요하면 같은 내용을 다시 보내 주세요"));
                    assert!(retained_notice::is_non_turn(&posts[0].1));
                    (db, pool)
                })
            });
            let key =
                json!({"identity":entry["input"]["identity"],"attempt":entry["input"]["attempt"]});
            let moved = runtime.block_on(mailbox.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let key = serde_json::from_value(key).map_err(|e| e.to_string())?;
                owner.notice_enqueued(&key)?;
                owner.requeue_known_not_sent().map(|moved| moved.len())
            }));
            assert_eq!(moved, Ok(0), "{case:?}: a told input is never resubmitted");
            let told = read();
            assert!(told["items"].as_array().unwrap().is_empty(), "{case:?}");
            assert_eq!(told["retained_inputs"].as_array().unwrap().len(), 1);
            if let Some((db, pool)) = notice_db {
                assert_eq!(told["retained_inputs"][0]["notice"]["enqueued"], true);
                runtime.block_on(async {
                    pool.close().await;
                    db.drop().await;
                });
            }
            assert!(rig.sends().is_empty(), "{case:?}: still no key");
        }
        drop(entered);
        tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
        drop(runtime);
        drop(root_guard);
        drop(root);
        drop(dedupe_guard);
        drop(env_guard);
    }
}

const MERGED: [(&str, &str); 2] = [("moved-a", "one original"), ("moved-b", "second original")];

fn merged(channel: u64, at: usize) -> crate::services::turn_orchestrator::PendingQueueItem {
    // Discord-range ids, so the owner fences these sources by identity.
    let id = 1_490_000_000_200_000_000u64 + channel * 10 + at as u64;
    serde_json::from_value(json!({"author_id":7,"channel_id":channel,"message_id":id,
        "source_message_ids":[id],"queued_generation":1,"text":MERGED[at].1}))
    .unwrap()
}

/// Two originals admitted under their own tickets and reserved as the one frame carrying both.
async fn merged_unit(
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    queue: std::path::PathBuf,
    attempt: Value,
    channel: u64,
) -> Result<(), String> {
    mailbox.v2_adopt(queue, "moved".into()).await?;
    for (at, (ticket, _)) in MERGED.iter().enumerate() {
        let admitted = mailbox.v2_admit_ticket(merged(channel, at), (*ticket).into());
        admitted.await.map_err(String::from)?;
    }
    mailbox
        .v2_request(move |slot| {
            let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
            let body = |item: &crate::services::turn_orchestrator::PendingQueueItem| {
                Some((String::new(), item.text.clone()))
            };
            slot.as_mut()
                .ok_or("no owner")?
                .reserve_unit(attempt, body)
                .map(drop)
        })
        .await
}

/// The owner a restart recovers from the queue file still fronts the held unit, refused nothing.
async fn restarted(
    queue: std::path::PathBuf,
    channel: u64,
    unit: usize,
) -> (
    crate::services::turn_orchestrator::ChannelMailboxHandle,
    crate::services::turn_orchestrator::ChannelMailboxRegistry,
) {
    use crate::services::discord::owner_recovery_for_test::recover;
    use crate::services::tui_input::human_frame::history::v2::Registry;
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let history = Registry::at(queue.with_extension("history"));
    let at = ("claude", channel, 20_000);
    recover(&mailbox, (queue, "moved".into()), history, None, at)
        .await
        .unwrap();
    let snapshot = mailbox.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
    let snapshot = snapshot.await.unwrap();
    assert_eq!(
        snapshot["items"].as_array().unwrap().len(),
        unit,
        "{snapshot}"
    );
    assert_eq!(
        snapshot["refused_inputs"].as_array().map_or(0, Vec::len),
        0,
        "{snapshot}"
    );
    (mailbox, registry)
}

/// The held front's next attempt: woken once by its watch, or granted by the boot drive after a
/// restart (`boot`, a merged unit); it reserves the same unit again and writes through `submit`.
async fn delivered(
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    (channel, attempt, boot): (u64, Value, bool),
    submit: impl FnOnce(String) -> Result<(), guarded_outcome::SubmissionError> + Send + 'static,
) -> effect::Completion {
    use crate::services::discord::owner_drive_for_test as drive;
    if !boot {
        let snapshot = mailbox.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let message = snapshot.await.unwrap()["items"][0]["message_id"]
            .as_u64()
            .unwrap();
        let (woken, wake) = tokio::sync::oneshot::channel();
        let woken = Arc::new(std::sync::Mutex::new(Some(woken)));
        let drive = Arc::new(drive::Drive {
            notice: None,
            mailbox: mailbox.clone(),
            channel,
            handoff: Arc::new(move |_| {
                woken.lock().unwrap().take().map(|woken| woken.send(()));
                Box::pin(async { Err("observed the owner wake".into()) })
            }),
            settled: None,
        });
        let (_, observed) = held_watch::watch_observed(drive, message);
        assert_eq!(observed.await.unwrap().verdict, held_watch::Verdict::Wake);
        tokio::time::timeout(Duration::from_secs(5), wake)
            .await
            .unwrap()
            .unwrap();
    }
    let writer = format!("{}#{PANE}", attempt["target"]["root"].as_str().unwrap());
    let mut attempt = attempt;
    attempt["nonce"] = format!("{}-again", attempt["nonce"].as_str().unwrap()).into();
    let reserved = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
        if boot {
            let body = |item: &crate::services::turn_orchestrator::PendingQueueItem| {
                Some((String::new(), item.text.clone()))
            };
            return owner.reserve_unit(attempt, body).map(drop);
        }
        let payload = json!({"frame":"one original","digest":"fixture","attribution":{}});
        let payload = serde_json::from_value(payload).map_err(|e| e.to_string())?;
        owner.reserve(attempt, payload).map(drop)
    });
    reserved.await.unwrap();
    let leaf = effect::created(
        Box::new(move |frame| guarded_outcome::capture_preparation(|| submit(frame))),
        Some(writer),
    );
    effect::run(mailbox, Arc::new(|| 10_001), leaf)
        .await
        .unwrap()
}

// A launch older than the restart, held by a person's draft, is woken by the
// restart-aware watch once the draft clears, and submits the original exactly once.
#[test]
fn a_restored_front_held_by_a_draft_wakes_once_the_draft_clears() {
    held_front_wakes_once_cleared(None, true);
}

// A permission prompt over the composer holds at once as a dialog; dismissing it wakes the front.
#[test]
fn a_front_held_by_a_permission_dialog_wakes_once_it_is_dismissed() {
    held_front_wakes_once_cleared(Some(DIALOG), true);
}

// With no readiness proof the first look still reads the dialog; the front wakes once a finished
// turn proves the source and the dialog is gone.
#[test]
fn a_dialog_over_an_unproven_front_holds_and_wakes_once_proven_and_dismissed() {
    held_front_wakes_once_cleared(Some(DIALOG), false);
}

const DIALOG: &str = " Bash command · from the adk-lane agent\n Recapture shots\n │ node capture.mjs\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel · Tab to amend · ctrl+x ctrl+k twice to stop background agen…";

fn held_front_wakes_once_cleared(dialog: Option<&str>, proven: bool) {
    use crate::services::discord::owner_drive_for_test as drive;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    readiness::initialize();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let logical = format!("i8161-draft-{}", uuid::Uuid::new_v4().simple());
    let channel = 816_110 + u64::from(dialog.is_some()) + u64::from(!proven);
    let native = uuid::Uuid::new_v4().to_string();
    let projects = root.path().join("projects");
    let path = projects.join("workspace").join(format!("{native}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let old = chrono::Utc::now() - chrono::Duration::hours(6);
    let append = |rows: &[serde_json::Value]| {
        use std::io::Write;
        let mut file = (std::fs::OpenOptions::new().create(true).append(true))
            .open(&path)
            .unwrap();
        for row in rows {
            let mut row = row.clone();
            row["sessionId"] = json!(native);
            writeln!(file, "{row}").unwrap();
        }
    };
    append(&[
        json!({"type":"user","timestamp":old,"message":{"role":"user","content":"earlier prompt"}}),
        json!({"type":"assistant","timestamp":old,"message":{"role":"assistant","content":[{"type":"text","text":"earlier answer"}]}}),
        json!({"type":"system","subtype":"turn_duration","timestamp":old}),
    ]);
    if !proven {
        append(&[
            json!({"type":"user","timestamp":chrono::Utc::now(),"message":{"role":"user","content":"current prompt"}}),
        ]);
    }
    let context: binding_context::BindingContext = serde_json::from_value(json!({
        "schema":1,"provider":"claude","created_at":old,"execution_nonce":NONCE,
        "tmux_session":logical,"channel_id":channel,"owner_runtime_root":"test","host":null,
        "expected_native_session_id":native,"launch_mode":"resume","provider_root":projects
    }))
    .unwrap();
    let launch = binding_context::PreparedIncarnation::create(context).unwrap();
    rig.run_provider(&launch.path, false);
    for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
        let marker = crate::services::tmux_common::session_temp_path(&logical, marker);
        std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, value).unwrap();
    }
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(true, Some(root.path().join("no-stop"))),
    );
    tui_prompt_dedupe::register_tmux_runtime_binding(
        &logical,
        TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(native.clone()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    readiness::test_support::daemon_restart(&logical);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .on_thread_start(rig.thread_installer(NODE, KEY, rig.socket(), SESSION))
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let socket = rig.socket().display().to_string();
    let attempt = json!({"nonce":"restored-draft-1","provider":"claude",
        "target":{"host":"herdr","owner":logical,"root":socket,"execution_nonce":NONCE},
        "source":{"kind":"pre_source","expected_session_id":null,
            "expected_transcript":null,"binding_watermark":null}});
    runtime
        .block_on(v2_cold_fixture(
            &mailbox,
            root.path().join("restored-draft.json"),
            attempt.clone(),
            "one original".into(),
            channel,
        ))
        .unwrap();
    let border = "─".repeat(52);
    let screen = |draft: &str| {
        json!({"type":"pane_read","read":{"pane_id":PANE,
        "source":"recent_unwrapped","text":format!("✻ Baked for 2s\n\n{border}\n❯ {draft}\n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"),
        "revision":1,"truncated":false}})
    };
    let held_screen = match dialog {
        Some(text) => json!({"type":"pane_read","read":{"pane_id":PANE,
            "source":"recent_unwrapped","text":text,"revision":1,"truncated":false}}),
        None => screen("a person's draft"),
    };
    rig.answer("pane.read", held_screen);
    let attached = |target: HerdrTarget| {
        Attached::for_test(
            NONCE.into(),
            native.clone(),
            path.clone(),
            target,
            true,
            false,
            None,
        )
    };
    let (_, target) = bound_target(&rig, &logical, 1);
    let first = attached(target.clone());
    let writer = format!("{socket}#{PANE}");
    let session = logical.clone();
    let leaf = effect::created(
        Box::new(move |frame: String| {
            guarded_outcome::capture_preparation(|| {
                let (sender, _receiver) = std::sync::mpsc::channel();
                write_for_test(&session, None, first, &frame, &sender, None).map(drop)
            })
        }),
        Some(writer.clone()),
    );
    let held = runtime
        .block_on(effect::run(&mailbox, Arc::new(|| 10_000), leaf))
        .unwrap();
    assert!(matches!(held, effect::Completion::NotSent(_)), "{held:?}");
    if dialog.is_some() {
        let refusal = format!("{held:?}");
        let hold = crate::services::discord::OwnerHoldForTest::from_refusal(&refusal);
        assert!(refusal.contains("Waits(Modal)") && refusal.contains("modal: true"));
        assert!(
            hold.unwrap().notice().contains("승인 창 응답 대기"),
            "{held:?}"
        );
    }
    assert!(rig.sends().is_empty(), "the hold takes no key");
    let snapshot = runtime
        .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
        .unwrap();
    assert_eq!(
        snapshot["items"].as_array().unwrap().len(),
        1,
        "the front stays"
    );
    assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
    let message = snapshot["items"][0]["message_id"].as_u64().unwrap();
    if !proven {
        assert!(readiness::observe_restored(&logical, Some(&path)).is_none());
        let at = chrono::Utc::now();
        append(&[
            json!({"type":"assistant","timestamp":at,"message":{"role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
            json!({"type":"system","subtype":"turn_duration","timestamp":at}),
        ]);
    }
    rig.answer("pane.read", screen(""));
    let (completed, completion) = tokio::sync::oneshot::channel();
    let completed = Arc::new(std::sync::Mutex::new(Some(completed)));
    let second = Arc::new(std::sync::Mutex::new(Some(attached(target))));
    let (m, a, session) = (mailbox.clone(), attempt, logical.clone());
    let drive = Arc::new(drive::Drive {
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: Arc::new(move |front| {
            assert_eq!(front.1.text, "one original");
            let (m, mut a, attached, done, writer, session) = (
                m.clone(),
                a.clone(),
                second.lock().unwrap().take().unwrap(),
                completed.clone(),
                writer.clone(),
                session.clone(),
            );
            Box::pin(async move {
                a["nonce"] = "restored-draft-2".into();
                m.v2_request(move |slot| {
                    slot.as_mut()
                        .unwrap()
                        .reserve(
                            serde_json::from_value(a).unwrap(),
                            serde_json::from_value(
                                json!({"frame":"one original","digest":"fixture","attribution":{}}),
                            )
                            .unwrap(),
                        )
                        .map(drop)
                })
                .await?;
                let leaf = effect::created(
                    Box::new(move |frame| {
                        guarded_outcome::capture_preparation(|| {
                            let (sender, _receiver) = std::sync::mpsc::channel();
                            write_for_test(&session, None, attached, &frame, &sender, None)
                                .map(drop)
                        })
                    }),
                    Some(writer),
                );
                let result = effect::run(&m, Arc::new(|| 10_001), leaf).await?;
                done.lock().unwrap().take().unwrap().send(result).unwrap();
                Ok(())
            })
        }),
        settled: None,
    });
    let observed = runtime.block_on(async {
        let (_, read) = held_watch::watch_observed(drive, message);
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .unwrap()
            .unwrap()
    });
    assert_eq!(
        observed.verdict,
        held_watch::Verdict::Wake,
        "the restart-aware watch wakes the front once the draft clears"
    );
    let result = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), completion)
            .await
            .unwrap()
            .unwrap()
    });
    assert_eq!(result, effect::Completion::Submitted);
    assert_eq!(rig.sends().len(), 2, "one paste and one Enter");
    tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
}
