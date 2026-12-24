//! Moved from src/services/claude/herdr_turn/first_input.rs: drives the discord input owner.

use crate::services::claude::herdr_turn::{
    Attached, composer, regression_attached, write_for_test,
};
use crate::services::claude_tui::{guarded_outcome, hook_server::HookEventKind, readiness};
use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn herdr_composer_refusal_keeps_real_owner_proof_and_wake_then_submits_once() {
    use crate::services::discord::{
        owner_drive_for_test as drive, owner_effect_for_test as effect,
        owner_held_watch_for_test as held_watch,
    };
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, SESSION,
    };
    let root = tempfile::tempdir().unwrap();
    let root_guard = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let registry_guard = rig.registry_on_this_thread();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .on_thread_start(rig.thread_installer(NODE, KEY, SESSION))
        .enable_all()
        .build()
        .unwrap();
    let entered = runtime.enter();
    let channel = 727487;
    let logical = "herdr-held-regression";
    let nonce = "00112233445566778899aabbccddee01";
    let native = uuid::Uuid::new_v4().to_string();
    let projects = root.path().join("projects");
    let transcript = projects.join("workspace").join(format!("{native}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let context: BindingContext = serde_json::from_value(serde_json::json!({
        "schema":1,"provider":"claude","created_at":chrono::Utc::now(),"execution_nonce":nonce,
        "tmux_session":logical,"channel_id":channel,"owner_runtime_root":"test","host":null,
        "expected_native_session_id":native,"launch_mode":"fresh","provider_root":projects
    }))
    .unwrap();
    let launch = PreparedIncarnation::create(context.clone()).unwrap();
    rig.run_provider(&launch.path, false);
    for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", nonce)] {
        let marker = session_host::session_temp_path(logical, marker);
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, value).unwrap();
    }
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let target = serde_json::json!({"host":"herdr","owner":logical,"root":rig.socket().display().to_string(),"execution_nonce":nonce});
    let attempt = serde_json::json!({"nonce":"held-attempt-1","provider":"claude","target":target,"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
    runtime
        .block_on(v2_cold_fixture(
            &mailbox,
            root.path().join("held.json"),
            attempt.clone(),
            "one original".into(),
            channel,
        ))
        .unwrap();
    let (_, attached) = regression_attached(&rig, logical, &transcript);
    readiness::test_support::forget_session(logical);
    readiness::note_hook(
        "claude",
        &HookEventKind::SessionStart,
        logical,
        &serde_json::json!({"session_id":native,"transcript_path":transcript,"source":"startup"}),
        Some(&context),
        Some(chrono::Utc::now()),
        false,
    );
    let rows = |rows: &[serde_json::Value]| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&transcript)
            .unwrap();
        for row in rows {
            writeln!(file, "{row}").unwrap();
        }
    };
    rows(&[serde_json::json!({"type":"user","sessionId":native,
        "message":{"role":"user","content":"typed at the terminal"}})]);
    let target = attached.target_for_test().clone();
    let fresh = || {
        let (native, path) = (native.clone(), transcript.clone());
        Attached::for_test(
            nonce.into(),
            native,
            path,
            target.clone(),
            false,
            false,
            None,
        )
    };
    let writer = format!("{}#{}", rig.socket().display(), PANE);
    let leaf = |attached: Attached| {
        effect::created(
            Box::new(move |frame: String| {
                composer::READY_WAIT_FOR_TESTS
                    .with(|wait| wait.set(Some(Duration::from_millis(50))));
                let result = guarded_outcome::capture_preparation(|| {
                    let (sender, _receiver) = std::sync::mpsc::channel();
                    write_for_test(logical, None, attached, &frame, &sender, None).map(drop)
                });
                composer::READY_WAIT_FOR_TESTS.with(|wait| wait.set(None));
                result
            }),
            Some(writer.clone()),
        )
    };
    let result = runtime
        .block_on(effect::run(&mailbox, Arc::new(|| 10000), leaf(fresh())))
        .unwrap();
    assert!(matches!(result, effect::Completion::NotSent(_)));
    let snapshot = runtime
        .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
        .unwrap();
    assert!(snapshot["head_injection"].is_null());
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
    assert!(rig.sends().is_empty());
    let message = snapshot["items"][0]["message_id"].as_u64().unwrap();
    rows(&[
        serde_json::json!({"type":"assistant","sessionId":native,
            "message":{"role":"assistant","content":[{"type":"text","text":"done"}]}}),
        serde_json::json!({"type":"system","subtype":"turn_duration","sessionId":native}),
    ]);
    let (woken, wake) = tokio::sync::oneshot::channel();
    let woken = Arc::new(std::sync::Mutex::new(Some(woken)));
    let drive = Arc::new(drive::Drive {
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: Arc::new(move |_| {
            if let Some(woken) = woken.lock().unwrap().take() {
                woken.send(()).unwrap();
            }
            Box::pin(async { Err("observed actual owner wake".into()) })
        }),
        settled: None,
    });
    let observed = runtime.block_on(async {
        let (_, observed) = held_watch::watch_observed(drive, message);
        observed.await.unwrap()
    });
    assert_eq!(observed.verdict, held_watch::Verdict::Wake);
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), wake)
            .await
            .unwrap()
            .unwrap()
    });
    let second = attempt.clone();
    runtime.block_on(mailbox.v2_request(move |slot| {
    let owner = slot.as_mut().unwrap();
    let mut second = second; second["nonce"] = "held-attempt-2".into();
    owner.reserve(serde_json::from_value(second).unwrap(), serde_json::from_value(serde_json::json!({"frame":"one original","digest":"fixture","attribution":{}})).unwrap()).map(drop)
})).unwrap();
    assert_eq!(
        runtime
            .block_on(effect::run(&mailbox, Arc::new(|| 10001), leaf(fresh())))
            .unwrap(),
        effect::Completion::Submitted
    );
    assert_eq!(
        rig.sends().len(),
        2,
        "one paste and one Enter after the wake"
    );
    let snapshot = runtime
        .block_on(mailbox.v2_request(|slot| slot.as_ref().unwrap().json()))
        .unwrap();
    assert!(snapshot["items"].as_array().unwrap().is_empty());
    assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
    drop(entered);
    drop(registry_guard);
    drop(root_guard);
}
