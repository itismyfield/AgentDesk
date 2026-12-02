use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
use crate::services::provider::CancelToken;
use crate::services::tui_o::shadow::{SourceId, binding_reader::source_id_for};
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};
use crate::test_support::wait::{WAIT_CAP, await_within};
// Publication tests need an enabled store, which Windows refuses without a directory fsync;
// the store's own Windows test holds that refusal.
#[cfg(unix)]
use {
    crate::services::tui_o::store::{InitOrigin, InitSource, OStore, StoreConfig},
    crate::services::tui_o::writer::activation::{
        self, ActivationFacts,
        test_hook::{self, Step},
    },
    crate::test_support::wait::{join_within, recv_within},
    sha2::Digest,
    std::sync::mpsc,
};

/// An admitted first turn with its incarnation, source and binding; it opens no store.
struct Admitted {
    candidate: Candidate,
    token: CancelToken,
    admission: Option<FirstAdmission>,
    prepared: PreparedIncarnation,
    source: SourceId,
    channel: u64,
    // The global lock outlives all source operations; the env guard outlives that lock.
    dedupe_guard: Option<std::sync::MutexGuard<'static, ()>>,
    root: Option<crate::config::TestRuntimeRootGuard>,
}

impl Admitted {
    fn new(channel: u64) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let dedupe_guard = dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        dedupe::reset_state_for_tests();
        let runtime = crate::config::runtime_root().unwrap();
        let tmux = format!("first-proof-{channel}");
        let sessions = runtime.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let prepared = PreparedIncarnation::prepare_pinned(
            "codex",
            &tmux,
            Some(channel),
            None,
            false,
            Some(sessions.canonicalize().unwrap()),
            (Some(first_prompt_digest("hi")), Some("legacy".into())),
        )
        .unwrap();
        let marker = PathBuf::from(crate::services::tmux_common::session_temp_path(
            &tmux,
            "spawn_nonce",
        ));
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(marker, &prepared.context.execution_nonce).unwrap();
        let path = sessions.join("rollout.jsonl");
        std::fs::write(
            &path,
            b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"s\"}}\n",
        )
        .unwrap();
        let source = source_id_for("s", &path).unwrap();
        let candidate = Candidate::reserved_late();
        let token = CancelToken::new();
        let admission = candidate
            .admit_first(channel, token.turn_nonce().unwrap(), "hi", &tmux, || Ok(0))
            .unwrap();
        candidate.attach_first_execution(&prepared.context, "hi", token.turn_nonce());
        dedupe::register_tmux_channel(&tmux, channel);
        dedupe::register_tmux_runtime_binding(&tmux, binding(&source));
        Self {
            candidate,
            token,
            admission: Some(admission),
            prepared,
            source,
            channel,
            dedupe_guard: Some(dedupe_guard),
            root: Some(root),
        }
    }
    fn proof(&self) -> FirstProof {
        let guard = self.candidate.lock();
        let proof = self.candidate.first_proof(&self.source).unwrap().unwrap();
        drop(guard);
        proof
    }
}

impl Drop for Admitted {
    fn drop(&mut self) {
        drop(self.admission.take());
        self.candidate.invalidate_first(None, None);
        dedupe::reset_state_for_tests();
        drop(self.dedupe_guard.take());
        drop(self.root.take());
    }
}

/// An admitted first turn plus the enabled store its publication writes to.
#[cfg(unix)]
struct Fixture {
    admitted: Admitted,
    store: Arc<OStore>,
}

#[cfg(unix)]
impl std::ops::Deref for Fixture {
    type Target = Admitted;
    fn deref(&self) -> &Admitted {
        &self.admitted
    }
}

#[cfg(unix)]
impl Fixture {
    fn new(channel: u64) -> Self {
        let admitted = Admitted::new(channel);
        let runtime = crate::config::runtime_root().unwrap();
        let store = Arc::new(
            OStore::open_if_enabled(&StoreConfig { enabled: true }, &runtime)
                .unwrap()
                .unwrap(),
        );
        Self { admitted, store }
    }
    fn activate(&self) -> Result<(), String> {
        activate(&self.store, self.channel, &self.candidate, &self.proof())
    }
}

fn binding(source: &SourceId) -> TuiRuntimeBinding {
    TuiRuntimeBinding {
        runtime_kind: CodexTui,
        output_path: source.path.display().to_string(),
        session_id: Some(source.session_id.clone()),
        relay_output_path: None,
        input_fifo_path: None,
        last_offset: 0,
        relay_last_offset: None,
    }
}
#[cfg(unix)]
fn activate(
    store: &OStore,
    channel: u64,
    candidate: &Candidate,
    proof: &FirstProof,
) -> Result<(), String> {
    activation::activate_takeover_proved(
        store,
        channel,
        (ActivationFacts::default(), 0),
        || Ok(false),
        candidate,
        || {
            if candidate.first_proof(&proof.source)?.as_ref() != Some(proof) {
                return Err("admission proof changed".into());
            }
            Ok(vec![InitSource {
                source_id: proof.source.clone(),
                delivery_start: 0,
                prefix_hash: hex::encode(sha2::Sha256::digest(b"")),
            }])
        },
        (InitOrigin::LateCodexTakeover, Some(proof)),
    )
}

#[cfg(unix)]
#[test]
fn execution_and_prompt_proof_fail_closed_before_publication() {
    for change in ["prompt", "nonce", "mapping", "source-id", "incarnation"] {
        let f = Fixture::new(8_165_102);
        let proof = f.proof();
        match change {
            "prompt" => f.candidate.attach_first_execution(
                &f.prepared.context,
                "different",
                f.token.turn_nonce(),
            ),
            "nonce" => {
                std::fs::write(
                    crate::services::tmux_common::session_temp_path(
                        &f.prepared.context.tmux_session,
                        "spawn_nonce",
                    ),
                    "retired",
                )
                .unwrap();
            }
            "mapping" => {
                assert!(dedupe::evict_dead_tmux_mirror(
                    &f.prepared.context.tmux_session
                ));
            }
            "source-id" => {
                let mut wrong = binding(&f.source);
                wrong.session_id = Some("other-session".into());
                dedupe::register_tmux_runtime_binding(&f.prepared.context.tmux_session, wrong);
            }
            "incarnation" => {
                std::fs::remove_file(&f.prepared.path).unwrap();
            }
            _ => unreachable!(),
        }
        let result = activate(&f.store, f.channel, &f.candidate, &proof);
        assert!(result.is_err(), "{change}");
        assert!(f.store.read_init(f.channel).unwrap().is_none(), "{change}");
    }
}
