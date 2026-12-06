#![cfg(unix)]

use crate::config::TestEnvVarGuard;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::hook_server::observation_ingress::{
    IngressOutcome, observe_binding_hook,
};
use crate::services::codex_tui::canary::CANARY_CHANNEL;
use crate::services::provider::{CancelToken, cancel_requested};
use crate::services::tui_prompt_dedupe::codex_verified::{self, DeliveryPermission};
use crate::services::tui_prompt_dedupe::*;
use crate::services::tui_prompt_dedupe::{
    self as dedupe,
    binding_context::{
        BINDING_HEADER, BindingContext, CapturedContext, HookBindingEnvelope, ObservedHookProcess,
        PreparedIncarnation,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, atomic::Ordering, mpsc};
use std::time::Duration;
use std::{
    fs,
    path::{Path, PathBuf},
};

const CANARY_TMUX: &str = "AgentDesk-codex-adk-codex-tui-e2e";

const ID: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";
const CHILD: &str = "019e660d-4859-7522-9cee-8ba7c4e7c744";
const PROMPT: &str = "첫 argv\n한글 e\u{301}";

fn digest(s: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(s.as_bytes()))
}

struct Fixture {
    _fake_tmux: crate::services::provider_teardown::test_support::FakeTmux,
    env: [TestEnvVarGuard; 2],
    root: tempfile::TempDir,
    context: BindingContext,
    _dedupe_lock: std::sync::MutexGuard<'static, ()>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Fixture {
    fn new(mode: &str, expected: Option<&str>) -> Self {
        Self::with_policy(mode, expected, Some("verified"))
    }
    fn with_policy(mode: &str, expected: Option<&str>, policy: Option<&str>) -> Self {
        Self::with_identity(mode, expected, policy, None, 584_504)
    }
    fn canary() -> Self {
        Self::with_identity(
            "fresh",
            None,
            Some("verified"),
            Some(CANARY_TMUX),
            CANARY_CHANNEL,
        )
    }
    fn with_identity(
        mode: &str,
        expected: Option<&str>,
        policy: Option<&str>,
        tmux: Option<&str>,
        channel: u64,
    ) -> Self {
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dedupe_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (root, env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        dedupe::reset_state_for_tests();
        binding_events::set_test_root(Some(root.path()));
        codex_verified::clear_permissions_for_tests();
        let sessions = root.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: tmux
                .map(str::to_owned)
                .unwrap_or_else(|| format!("verified-{}", uuid::Uuid::new_v4().simple())),
            channel_id: Some(channel),
            owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: expected.map(str::to_owned),
            launch_mode: mode.into(),
            provider_root: Some(sessions.canonicalize().unwrap()),
            first_prompt_digest: Some(digest(PROMPT)),
            source_policy: policy.map(str::to_owned),
            resume_start: None,
        };
        PreparedIncarnation::create(context.clone()).unwrap();
        let marker =
            crate::services::tmux_common::session_temp_path(&context.tmux_session, "spawn_nonce");
        fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        fs::write(marker, &context.execution_nonce).unwrap();
        register_tmux_channel(&context.tmux_session, channel);
        codex_verified::set_permission_for_tests(&context, DeliveryPermission::Allowed);
        let fake_tmux = crate::services::provider_teardown::test_support::FakeTmux::install(
            &context.tmux_session,
        );
        Self {
            _fake_tmux: fake_tmux,
            env,
            root,
            context,
            _dedupe_lock: dedupe_lock,
            _env_lock: env_lock,
        }
    }
    fn path(&self, id: &str) -> PathBuf {
        self.context
            .provider_root
            .as_ref()
            .unwrap()
            .join(format!("rollout-{id}.jsonl"))
    }
    fn header(&self, id: &str, child: bool) -> u64 {
        let source = if child {
            json!({"subagent":{"thread_spawn":{"parent_thread_id":ID}}})
        } else {
            json!("cli")
        };
        let meta = json!({"type":"session_meta", "timestamp":(self.context.created_at + chrono::Duration::seconds(1)).to_rfc3339(), "payload":{"id":id,"timestamp":(self.context.created_at + chrono::Duration::seconds(1)).to_rfc3339(),"cwd":self.root.path(),"source":source,"originator":"codex_cli_rs"}});
        fs::write(self.path(id), format!("{meta}\n")).unwrap();
        fs::metadata(self.path(id)).unwrap().len()
    }
    fn send(
        &self,
        event: &str,
        id: &str,
        prompt: Value,
        captured: Option<BindingContext>,
    ) -> IngressOutcome {
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(
                captured.unwrap_or_else(|| self.context.clone()).into(),
            ),
            observed: ObservedHookProcess::default(),
        };
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
        let mut payload =
            json!({"session_id":id,"transcript_path":self.path(id),"source":"startup"});
        if prompt != json!({"test_missing_prompt":true}) {
            payload["prompt"] = prompt;
        }
        observe_binding_hook("codex", event, Some(id), Some(id), &payload, &headers)
    }
    fn fold(&self) -> binding_events::codex::Fold {
        binding_events::codex::read_ownership(&self.context).unwrap()
    }
    fn raw(&self) -> Option<TuiRuntimeBinding> {
        dedupe::with_tmux_entries_for_tests(&self.context.tmux_session, |binding, _| {
            binding.clone().map(|entry| entry.0)
        })
    }
    fn marker(&self) -> PathBuf {
        PathBuf::from(crate::services::tmux_common::session_temp_path(
            &self.context.tmux_session,
            crate::services::tmux_common::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
        ))
    }
    fn absent(&self) {
        assert!(self.raw().is_none());
        assert!(!self.marker().exists());
    }
    fn consumer(&self) -> Option<TuiRuntimeBinding> {
        runtime_binding_for_tmux_session(&self.context.tmux_session)
    }
    fn assert_proof(&self) {
        assert!(self.fold().verified.is_some());
        assert!(self.consumer().is_some());
        assert!(self.marker().is_file());
    }
    fn binding(&self) -> TuiRuntimeBinding {
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::CodexTui,
            output_path: self.path(ID).display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(ID.into()),
            last_offset: 0,
            relay_last_offset: Some(0),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        binding_events::APPEND_FAULT.with(|f| f.set(None));
        codex_verified::clear_permissions_for_tests();
        if let Some(channel) = self.context.channel_id {
            binding_events::forget_channel_for_tests(channel);
        }
        binding_events::set_test_root(None);
        dedupe::reset_state_for_tests();
        let _ = &self.env;
    }
}

#[test]
fn restart_restores_native_and_relay_checkpoints_in_their_own_namespaces() {
    for generic in [false, true] {
        let h = Fixture::new("fresh", None);
        h.header(ID, false);
        h.send("session-start", ID, Value::Null, None);
        let n = fs::metadata(h.path(ID)).unwrap().len();
        let relay =
            crate::services::tmux_common::session_temp_path(&h.context.tmux_session, "jsonl");
        fs::write(&relay, "delivered\nunread relay bytes\n").unwrap();
        let mut candidate = h.binding();
        candidate.relay_output_path = Some(relay.clone());
        candidate.relay_last_offset = Some(fs::metadata(&relay).unwrap().len());
        register_tmux_runtime_binding(&h.context.tmux_session, candidate.clone());
        assert!(advance_tmux_runtime_binding_offset(
            &h.context.tmux_session,
            h.path(ID).to_str().unwrap(),
            n
        ));
        assert!(advance_tmux_runtime_binding_offset(
            &h.context.tmux_session,
            &relay,
            10
        ));
        let before = h.consumer().unwrap();
        assert_eq!(before.last_offset, n);
        assert_eq!(before.relay_last_offset, Some(10));
        let fold = h.fold();
        dedupe::reset_state_for_tests();
        binding_events::forget_channel_for_tests(584_504);
        if generic {
            register_tmux_runtime_binding(&h.context.tmux_session, candidate);
        } else {
            register_tmux_channel(&h.context.tmux_session, 584_504);
            codex_verified::resolve_registered_claims();
        }
        assert_eq!(h.fold(), fold);
        let restored = h.consumer().unwrap();
        assert_eq!(restored.last_offset, n);
        assert_eq!(restored.relay_last_offset, Some(10));
        assert_eq!(restored.relay_output_path, Some(relay));
        assert_ne!(restored.last_offset, restored.relay_last_offset.unwrap());
    }
}

#[test]
fn append_failure_cannot_publish_proof_runtime_or_marker() {
    for phase in ["write", "sync"] {
        let h = Fixture::new("fresh", None);
        h.header(ID, false);
        binding_events::APPEND_FAULT.with(|f| f.set(Some(phase)));
        let outcome = h.send("session-start", ID, Value::Null, None);
        binding_events::APPEND_FAULT.with(|f| f.set(None));
        assert!(outcome.refused_for_test(), "{phase}: {outcome:?}");
        assert!(h.fold().verified.is_none());
        h.absent();
    }
}

#[test]
fn marker_failure_retains_durable_proof_and_retry_does_not_append() {
    let h = Fixture::new("fresh", None);
    h.header(ID, false);
    fs::create_dir_all(h.marker()).unwrap();
    let outcome = h.send("session-start", ID, Value::Null, None);
    assert!(outcome.refused_for_test(), "{outcome:?}");
    assert!(h.fold().verified.is_some());
    assert!(h.raw().is_none());
    let before = h.fold();
    fs::remove_dir(h.marker()).unwrap();
    codex_verified::resolve_registered_claims();
    h.assert_proof();
    assert_eq!(h.fold(), before);
}

#[test]
fn cached_generic_binding_and_forged_marker_cannot_satisfy_a_getter() {
    let h = Fixture::new("fresh", None);
    h.header(ID, false);
    let cached = (
        TuiRuntimeBinding {
            last_offset: u64::MAX,
            relay_last_offset: Some(u64::MAX),
            ..h.binding()
        },
        Instant::now(),
    );
    dedupe::with_tmux_entries_for_tests(&h.context.tmux_session, |binding, _| {
        *binding = Some(cached)
    });
    fs::write(
        h.marker(),
        serde_json::to_vec(
            &json!({"rollout_path":h.path(ID), "session_id":ID, "rollout_start_offset":u64::MAX}),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(h.consumer().is_none());
    assert!(runtime_bindings_for_kind(RuntimeHandoffKind::CodexTui).is_empty());
    h.send("session-start", ID, Value::Null, None);
    h.assert_proof();
    assert_eq!(h.consumer().unwrap().last_offset, 0);
    let mut marker: Value = serde_json::from_slice(&fs::read(h.marker()).unwrap()).unwrap();
    assert_eq!(marker["rollout_start_offset"], json!(0));
    marker["codex_ownership"]["proof_seq"] = json!(u64::MAX);
    fs::write(h.marker(), serde_json::to_vec(&marker).unwrap()).unwrap();
    assert!(h.consumer().is_none());
}

fn with_selector_deadline<T>(select: impl FnOnce(Arc<CancelToken>) -> T) -> T {
    let cancel = Arc::new(CancelToken::new());
    let result = std::thread::scope(|scope| {
        let (_completion, finished) = mpsc::channel::<()>();
        let deadline_token = &cancel;
        scope.spawn(move || {
            if finished.recv_timeout(Duration::from_secs(2)) == Err(mpsc::RecvTimeoutError::Timeout)
            {
                deadline_token.cancelled.store(true, Ordering::Release);
            }
        });
        select(cancel.clone())
    });
    assert!(
        !cancel_requested(Some(&cancel)),
        "selection hit its deadline"
    );
    result
}

fn append_tail_response(path: &Path, text: &str) {
    use std::io::Write;
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    for record in [
        json!({"type":"response_item","payload":{"type":"message","role":"assistant", "content":[{"type":"output_text","text":text}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","last_agent_message":text}}),
    ] {
        writeln!(file, "{record}").unwrap();
    }
}

#[test]
fn actual_fresh_selector_uses_canary_proof_and_other_channels_keep_newest_mtime() {
    for canary in [true, false] {
        let h = if canary {
            Fixture::canary()
        } else {
            Fixture::new("fresh", None)
        };
        let _codex_home =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("CODEX_HOME", h.root.path());
        h.header(ID, false);
        h.send("session-start", ID, Value::Null, None);
        h.assert_proof();
        append_tail_response(&h.path(ID), "owned-source");
        h.header(CHILD, false);
        append_tail_response(&h.path(CHILD), "newer-unowned-source");
        for (id, seconds) in [(ID, 10), (CHILD, 20)] {
            fs::File::options()
                .write(true)
                .open(h.path(id))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
                .unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let result = with_selector_deadline(|cancel| {
            crate::services::codex_tui::rollout_tail::tail_latest_rollout_for_cwd_with_handoff_for_tmux(
                h.root.path(), std::time::UNIX_EPOCH, tx, Some(cancel), || false,
                &h.context.tmux_session, Some(PROMPT),
            )
        });
        let result = result.expect("the selected owned source must complete before the deadline");
        let expected = if canary { ID } else { CHILD };
        assert_eq!(
            result.rollout_path.canonicalize().unwrap(),
            h.path(expected).canonicalize().unwrap()
        );
        assert_eq!(result.session_id.as_deref(), Some(expected));
        let messages: Vec<_> = rx.try_iter().collect();
        assert!(messages.iter().any(|message| matches!(message,
            crate::services::agent_protocol::StreamMessage::Text { content }
                if content == if canary {"owned-source"} else {"newer-unowned-source"})));
        if canary {
            assert_eq!(h.consumer().unwrap().last_offset, 0);
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(h.marker()).unwrap()).unwrap()["rollout_start_offset"],
                json!(0)
            );
        }
    }
}

#[path = "codex_verified_executed_resume_tests.rs"]
mod executed_resume;
