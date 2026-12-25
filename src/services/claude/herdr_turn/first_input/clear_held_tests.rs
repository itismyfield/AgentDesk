use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude::herdr_turn::{Attached, composer, write_for_test};
use crate::services::claude_tui::guarded_outcome;
use crate::services::claude_tui::{hook_server::HookEventKind, readiness};
use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
use crate::services::discord::{
    owner_drive_for_test as drive, owner_effect_for_test as effect,
    owner_held_watch_for_test as held_watch,
};
use crate::services::krx_claude_tests::claude_herdr_first_input::NONCE;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::session_host::{self, HerdrTarget};
use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;
use crate::services::tui_prompt_dedupe::{
    self as dedupe, binding_context, binding_events as events,
};
use serde_json::{Value, json};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

struct Source {
    context: binding_context::BindingContext,
    path: PathBuf,
    payload: Value,
    previous_root: Option<PathBuf>,
    channel: u64,
}
impl Source {
    fn new(root: &Path, logical: &str, channel: u64) -> Self {
        readiness::initialize();
        let project = root.join("projects/project");
        std::fs::create_dir_all(&project).unwrap();
        let native = uuid::Uuid::new_v4().to_string();
        let old = project.join(format!("{native}.jsonl"));
        std::fs::write(
            &old,
            "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        )
        .unwrap();
        let context: binding_context::BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":chrono::Utc::now(),
            "execution_nonce":NONCE,"tmux_session":logical,"channel_id":channel,
            "owner_runtime_root":"test","host":"herdr","expected_native_session_id":native,
            "launch_mode":"fresh","provider_root":root.join("projects")
        }))
        .unwrap();
        binding_context::PreparedIncarnation::create(context.clone()).unwrap();
        let marker = session_host::session_temp_path(logical, "spawn_nonce");
        std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, NONCE).unwrap();
        dedupe::register_tmux_runtime_binding(
            logical,
            TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: old.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(native.clone()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let previous_root = events::test_root();
        events::set_test_root(Some(root));
        let payload = json!({"source":"startup","session_id":native,"transcript_path":old});
        let hook = events::HookSignal::from_payload_for_test("session_start", &payload);
        let meta = std::fs::metadata(&old).unwrap();
        events::record_verified(
            &events::Proposal {
                channel_id: channel,
                provider: "claude",
                tmux_session: logical,
                session_id: Some(&native),
                path: old.to_str().unwrap(),
                replaced: None,
                cause: events::CauseSource::Hook(events::BindingCause::Startup),
                hook: Some(&hook),
            },
            &events::SourceId {
                session_id: native.clone(),
                path: old.clone(),
                dev: meta.dev(),
                ino: meta.ino(),
            },
        )
        .unwrap();
        let mut source = Self {
            context,
            path: old,
            payload: Value::Null,
            previous_root,
            channel,
        };
        source.clear();
        source
    }
    fn clear(&mut self) {
        let native = uuid::Uuid::new_v4().to_string();
        self.path = self.path.with_file_name(format!("{native}.jsonl"));
        self.payload = json!({"source":"clear","session_id":native,"transcript_path":self.path});
        let hook = events::HookSignal::from_payload_for_test("session_start", &self.payload);
        events::record_pending(&events::Proposal {
            channel_id: self.channel,
            provider: "claude",
            tmux_session: &self.context.tmux_session,
            session_id: Some(&native),
            path: self.path.to_str().unwrap(),
            replaced: None,
            cause: events::CauseSource::Hook(events::BindingCause::Clear),
            hook: Some(&hook),
        })
        .unwrap();
    }
    fn start(&self) {
        let logical = &self.context.tmux_session;
        readiness::note_hook(
            "claude",
            &HookEventKind::SessionStart,
            logical,
            &self.payload,
            Some(&self.context),
            Some(chrono::Utc::now()),
            false,
        );
        assert!(readiness::observe(logical, Some(&self.path)).is_some());
    }
    fn attached(&self, target: HerdrTarget) -> Attached {
        Attached::for_test(
            NONCE.into(),
            self.path.file_stem().unwrap().to_str().unwrap().into(),
            self.path.clone(),
            target,
            true,
            true,
            None,
        )
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        dedupe::clear_tmux_runtime_binding(&self.context.tmux_session);
        events::set_test_root(self.previous_root.as_deref());
    }
}

#[derive(Clone, Copy)]
enum Case {
    SamePath,
    ChangedPath = 2,
}

fn run(case: Case) {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let install = rig.thread_installer(NODE, KEY, SESSION);
    let events_root = root.path().to_path_buf();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .on_thread_start(move || {
            install();
            events::set_test_root(Some(&events_root));
        })
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let logical = "herdr-clear-held";
    let marker = session_host::session_temp_path(logical, "host_kind");
    std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, "herdr").unwrap();
    let channel = 7_274_880 + case as u64;
    let mut source = Source::new(root.path(), logical, channel);
    rig.run_provider(
        &binding_context::context_path("claude", NONCE).unwrap(),
        false,
    );
    let old_binding = dedupe::runtime_binding_for_tmux_session(logical)
        .unwrap()
        .output_path;
    let (_, target) = crate::services::krx_claude_tests::claude_herdr_first_input::bound_target(
        &rig, logical, channel,
    );
    let attached = source.attached(target.clone());
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let attempt = json!({"nonce":"clear-held-1","provider":"claude",
        "target":{"host":"herdr","owner":logical,"root":rig.socket().display().to_string(),"execution_nonce":NONCE},
        "source":{"kind":"pre_source","expected_session_id":attached.session_id_for_test(),
            "expected_transcript":source.path,"binding_watermark":null}});
    runtime
        .block_on(v2_cold_fixture(
            &mailbox,
            root.path().join("held-clear.json"),
            attempt.clone(),
            "one original".into(),
            channel,
        ))
        .unwrap();
    let writer = format!("{}#{PANE}", rig.socket().display());
    let leaf = effect::created(
        Box::new(move |frame| {
            composer::READY_WAIT_FOR_TESTS.with(|wait| wait.set(Some(Duration::from_millis(50))));
            let held = guarded_outcome::capture_preparation_value(|| {
                let (sender, _receiver) = std::sync::mpsc::channel();
                write_for_test(logical, None, attached, &frame, &sender, None).map(drop)
            });
            composer::READY_WAIT_FOR_TESTS.with(|wait| wait.set(None));
            held
        }),
        Some(writer.clone()),
    );
    let held = runtime
        .block_on(effect::run(&mailbox, Arc::new(|| 10000), leaf))
        .unwrap();
    assert!(matches!(held, effect::Completion::NotSent(_)), "{held:?}");
    let snapshot = runtime
        .block_on(mailbox.v2_request(|s| s.as_ref().unwrap().json()))
        .unwrap();
    assert!(snapshot["head_injection"].is_null());
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["items"][0]["text"], "one original");
    assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
    assert!(rig.sends().is_empty());
    let message = snapshot["items"][0]["message_id"].as_u64().unwrap();
    let attached = source.attached(target);
    if matches!(case, Case::ChangedPath) {
        source.clear();
    }
    source.start();
    let (completed, mut completion) = tokio::sync::oneshot::channel();
    let completed = Arc::new(std::sync::Mutex::new(Some(completed)));
    let attached = Arc::new(std::sync::Mutex::new(Some(attached)));
    let (m, a) = (mailbox.clone(), attempt.clone());
    let drive = Arc::new(drive::Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff: Arc::new(move |front| {
            assert_eq!(front.1.message_id, message);
            assert_eq!(front.1.text, "one original");
            let (m, mut a, attached, done, writer) = (
                m.clone(),
                a.clone(),
                attached.lock().unwrap().take().unwrap(),
                completed.clone(),
                writer.clone(),
            );
            Box::pin(async move {
                a["nonce"] = "clear-held-2".into();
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
                        guarded_outcome::capture_preparation_value(|| {
                            let (sender, _receiver) = std::sync::mpsc::channel();
                            write_for_test(logical, None, attached, &frame, &sender, None).map(drop)
                        })
                    }),
                    Some(writer),
                );
                let result = effect::run(&m, Arc::new(|| 10001), leaf).await?;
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
    if matches!(case, Case::ChangedPath) {
        assert_eq!(observed.verdict, held_watch::Verdict::Keep);
        assert!(matches!(
            completion.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(rig.sends().is_empty());
        return;
    }
    assert_eq!(
        observed.verdict,
        held_watch::Verdict::Wake,
        "clear held watch must reuse its explicit source"
    );
    let result = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), completion)
            .await
            .unwrap()
            .unwrap()
    });
    assert_eq!(result, effect::Completion::Submitted);
    let sends = rig.sends();
    assert_eq!(
        sends.len(),
        2,
        "same original needs one paste and one Enter: {sends:?}"
    );
    assert_eq!(
        sends
            .iter()
            .filter(|s| s["text"].as_str() == Some("\u{1b}[200~one original\u{1b}[201~"))
            .count(),
        1
    );
    assert_eq!(
        sends
            .iter()
            .filter(|s| s["keys"]
                .as_array()
                .is_some_and(|k| k.iter().any(|v| v == "enter")))
            .count(),
        1
    );
    let snapshot = runtime
        .block_on(mailbox.v2_request(|s| s.as_ref().unwrap().json()))
        .unwrap();
    assert!(snapshot["items"].as_array().unwrap().is_empty());
    assert!(snapshot["retained_inputs"].as_array().unwrap().is_empty());
    assert!(
        !source.path.exists(),
        "first submission precedes JSONL publication"
    );
    assert_eq!(
        dedupe::runtime_binding_for_tmux_session(logical)
            .unwrap()
            .output_path,
        old_binding
    );
}

#[test]
fn a_clear_held_before_its_start_signal_wakes_and_submits_the_original_once() {
    run(Case::SamePath)
}
#[test]
fn clear_held_watch_never_wakes_for_a_different_latest_path() {
    run(Case::ChangedPath)
}
