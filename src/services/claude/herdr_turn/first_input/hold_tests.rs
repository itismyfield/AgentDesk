use crate::services::claude::herdr_turn::hold_record::{self, Held, SendOutcome, UnsentProof};
use crate::services::claude::herdr_turn::{
    Attached, Notice, held_record_for_test, record_outcome_for_test, regression_attached,
    write_for_test,
};
use crate::services::claude_tui::guarded_outcome;
use crate::services::claude_tui::host_input::InputRun;
use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
use crate::services::session_host;
use std::path::Path;
use std::sync::Arc;

/// A8, A9: a hold left before its first key keeps the owner's front Held and watched, then
/// releases after receipt expiry and its notice row; the next input submits once.
#[test]
fn hold_resolve_crash_after_hold_before_first_key_holds_front_then_releases_and_submits_once() {
    crash_then_next_input(Left::Unread);
}

/// The expired hold's frame still whole in the composer is cleared before the next input, which
/// would otherwise read it as a draft and stay held.
#[test]
fn hold_resolve_clears_its_left_frame_then_the_next_input_submits_once() {
    crash_then_next_input(Left::Cleared);
}

#[test]
fn hold_resolve_clears_its_frame_below_an_effort_row_before_the_next_input() {
    crash_then_next_input(Left::Effort);
}

/// A capture that reads but shows no composer after the clearing keys releases the hold too.
#[test]
fn hold_resolve_releases_when_the_pane_reads_unread_after_its_clearing_keys() {
    crash_then_next_input(Left::UnreadAfterKeys);
}

/// What the composer shows when the next input judges the expired hold.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Left {
    /// The capture fails.
    Unread,
    /// Our frame, then an empty composer after the keys.
    Cleared,
    Effort,
    /// Our frame, then a pane whose composer no longer reads.
    UnreadAfterKeys,
}

const LEFT: &str = "[User: a] earlier input";

fn screen(composer: &str, case: Left) -> serde_json::Value {
    let (width, status) = if case == Left::Effort {
        (46, format!("{:>44}", "◆ medium · /effort"))
    } else {
        (52, String::new())
    };
    let border = "─".repeat(width);
    let text = format!(
        "✻ Baked for 2s\n{status}\n{border}\n❯ {composer}\n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
    );
    serde_json::json!({"type":"pane_read","read":{"pane_id":session_host::herdr_socket_rig_tests::PANE,"source":"recent_unwrapped","text":text,"revision":1,"truncated":false}})
}

fn crash_then_next_input(case: Left) {
    let residue = case != Left::Unread;
    use crate::services::discord::{
        owner_effect_for_test as effect, owner_held_watch_for_test as held_watch,
    };
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, SESSION,
    };
    let root = tempfile::tempdir().unwrap();
    let root_guard = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let registry_guard = rig.registry_on_this_thread();
    let context = rig.context("00112233445566778899aabbccddee01");
    rig.run_provider(&context, false);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .on_thread_start(rig.thread_installer(NODE, KEY, SESSION))
        .enable_all()
        .build()
        .unwrap();
    let entered = runtime.enter();
    let (channel, logical) = match case {
        Left::Cleared => (727489, "herdr-hold-residue"),
        Left::Effort => (727491, "herdr-hold-effort"),
        Left::UnreadAfterKeys => (727490, "herdr-hold-unread-after"),
        Left::Unread => (727488, "herdr-hold-resolve"),
    };
    let marker = session_host::session_temp_path(logical, "host_kind");
    std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, "herdr").unwrap();
    let transcript = root.path().join("not-created.jsonl");
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let target = serde_json::json!({"host":"herdr","owner":logical,"root":rig.socket().display().to_string(),"execution_nonce":"00112233445566778899aabbccddee01"});
    let attempt = serde_json::json!({"nonce":"hold-attempt-1","provider":"claude","target":target,"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
    let fixture = v2_cold_fixture(
        &mailbox,
        root.path().join("hold.json"),
        attempt.clone(),
        "next input".into(),
        channel,
    );
    runtime.block_on(fixture).unwrap();
    rig.answer("pane.read", screen("", case));
    let (_, attached) = regression_attached(&rig, logical, &transcript);
    let ago = chrono::Utc::now() - chrono::Duration::hours(1);
    let frame = if case == Left::Effort {
        "[User: a] hold me"
    } else {
        LEFT
    };
    let mut left = held_record_for_test(logical, &attached, frame, 0, ago);
    left.recorded_at = ago.to_rfc3339();
    hold_record::write(&left).unwrap();
    let notices = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer = format!("{}#{}", rig.socket().display(), PANE);
    let leaf = |attached: Attached, notice: Option<Arc<Notice>>| {
        effect::created(
            true,
            Box::new(move |frame: String| {
                guarded_outcome::capture_preparation(|| {
                    let (sender, _receiver) = std::sync::mpsc::channel();
                    write_for_test(logical, None, attached, &frame, &sender, notice.as_deref())
                        .map(drop)
                })
            }),
            Some(writer.clone()),
        )
    };
    let held = runtime.block_on(effect::run(
        &mailbox,
        Arc::new(|| 10000),
        leaf(attached, None),
    ));
    assert!(matches!(held.unwrap(), effect::Completion::NotSent(_)));
    let snapshot = runtime
        .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
        .unwrap();
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
    assert!(held_watch::armed(channel) && rig.sends().is_empty());
    let mut second = attempt;
    second["nonce"] = "hold-attempt-2".into();
    runtime
        .block_on(mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let prepared =
                serde_json::json!({"frame":"next input","digest":"fixture","attribution":{}});
            owner
                .reserve(
                    serde_json::from_value(second).unwrap(),
                    serde_json::from_value(prepared).unwrap(),
                )
                .map(drop)
        }))
        .unwrap();
    let seen = notices.clone();
    let notice: Arc<Notice> = Arc::new(move |hold: &str| {
        seen.lock().unwrap().push(hold.to_owned());
        Ok(7)
    });
    if residue {
        let after = match case {
            Left::Cleared | Left::Effort => screen("", case),
            _ => {
                serde_json::json!({"type":"pane_read","read":{"pane_id":PANE,"source":"recent_unwrapped","text":"✻ Baked for 2s\n\nloading","revision":2,"truncated":false}})
            }
        };
        rig.answer("pane.read", screen(frame, case));
        rig.answer_after_key("backspace", "pane.read", after);
    } else {
        // The same execution's next capture can fail while the transcript still proves readiness.
        rig.answer("pane.read", serde_json::json!({"type":"ok"}));
    }
    let (_, attached) = regression_attached(&rig, logical, &transcript);
    let submitted = runtime.block_on(effect::run(
        &mailbox,
        Arc::new(|| 10001),
        leaf(attached, Some(notice)),
    ));
    assert_eq!(submitted.unwrap(), effect::Completion::Submitted);
    let sends = rig.sends();
    let (cleanup, input) = sends.split_at(sends.len().saturating_sub(2));
    let backspaces: usize = (cleanup.iter())
        .map(|send| {
            send["keys"].as_array().map_or(0, |keys| {
                keys.iter().filter(|key| *key == "backspace").count()
            })
        })
        .sum();
    assert_eq!(
        backspaces,
        if residue { frame.chars().count() } else { 0 },
        "{sends:?}"
    );
    assert!(
        cleanup.iter().all(|send| send["text"].is_null()),
        "{sends:?}"
    );
    assert_eq!(input.len(), 2, "{sends:?}");
    assert_eq!(input[0]["text"], "\u{1b}[200~next input\u{1b}[201~");
    assert_eq!(input[1]["keys"], serde_json::json!(["enter"]));
    assert_eq!(*notices.lock().unwrap(), vec![left.hold_id.clone()]);
    assert_eq!(hold_record::read(&left.execution_nonce), Ok(None));
    let (_, attached) = regression_attached(&rig, logical, &transcript);
    let refused = InputRun::Indeterminate {
        confirmed: 1,
        cause: crate::services::claude_tui::host_input::StopCause::Refused(
            crate::services::claude_tui::host_input::InputRefusal::Unknown,
        ),
    };
    record_outcome_for_test(
        held_record_for_test(logical, &attached, "next input", 0, ago),
        &refused,
    );
    let Ok(Some(Held::V2(record))) = hold_record::read(attached.nonce_for_test()) else {
        panic!("the outcome rewrote the in-flight record");
    };
    let recorded = (
        record.send_outcome,
        record.unsent_proof,
        record.outcome_at.is_some(),
    );
    assert_eq!(
        recorded,
        (SendOutcome::EnterRefused, UnsentProof::SendOutcome, true)
    );
    drop(entered);
    drop(registry_guard);
    drop(root_guard);
}

/// A hold a restart left in flight, with no later input, still logs its long in-flight warning
/// once from the periodic Herdr reconnect pass.
#[test]
fn restart_left_in_flight_hold_warns_once_without_a_next_input() {
    use crate::services::discord::recovery_engine::herdr_reader::reconnect_restarted_herdr_with_shared;
    use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(log.reopen().unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let ago = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let transcript = root.path().join("left.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let left: hold_record::HoldRecord = serde_json::from_value(serde_json::json!({
        "schema": 2, "recorded_at": ago, "provider": "claude", "logical_key": "restart-left",
        "execution_nonce": "restart-left", "hold_id": "restart-left-hold",
        "frame_sha256": "0", "screen_exact": true,
        "transcript": transcript.display().to_string(), "file": null, "offset_before": 0,
        "started_at": ago, "send_outcome": "in_flight", "outcome_at": null,
        "unsent_proof": "none", "cleanup_phase": "none", "cleanup_at": null,
        "reservation": null, "unclear_passes": 0, "notice_intent_at": null,
        "notice_enqueued_at": null
    }))
    .unwrap();
    hold_record::write(&left).unwrap();
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    for _ in 0..2 {
        reconnect_restarted_herdr_with_shared(
            &shared,
            &crate::services::provider::ProviderKind::Claude,
        );
    }
    let warned = std::fs::read_to_string(log.path()).unwrap();
    let lines: Vec<&str> = (warned.lines())
        .filter(|line| line.contains("input hold still in flight"))
        .collect();
    assert_eq!(lines.len(), 1, "{warned}");
    assert!(lines[0].contains("restart-left-hold"), "{warned}");
    assert!(matches!(
        hold_record::read("restart-left"),
        Ok(Some(Held::V2(_)))
    ));
}
