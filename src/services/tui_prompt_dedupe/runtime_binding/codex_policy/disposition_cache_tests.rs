//! A kept source policy is reused only while every input it was judged from stands still.

use super::*;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe as dedupe;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use std::{fs, path::Path};

fn codex_context(root: &Path, policy: Option<&str>) -> BindingContext {
    BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        tmux_session: format!("cache-{}", uuid::Uuid::new_v4().simple()),
        channel_id: Some(584_505),
        owner_runtime_root: session_host::current_tmux_owner_marker(),
        host: None,
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(root.canonicalize().unwrap()),
        first_prompt_digest: None,
        source_policy: policy.map(str::to_owned),
        resume_start: None,
    }
}

/// `Some(context)` for a verified pin, `None` for legacy, judged through the cache.
fn judge(tmux: &str) -> Option<String> {
    match session_host::with_tmux_source_authority(tmux, super::super::disposition) {
        SourcePolicyState::Legacy => None,
        SourcePolicyState::VerifiedUnavailable => Some("unavailable".into()),
        SourcePolicyState::VerifiedCurrent(pin) => Some(pin.into_context().execution_nonce),
    }
}

fn judged() -> usize {
    JUDGED.with(|count| count.replace(0))
}

fn settled(ahead: bool) {
    AHEAD.with(|clock| {
        clock.set(if ahead {
            Duration::from_secs(3)
        } else {
            Duration::ZERO
        })
    });
}

struct Pane {
    context: BindingContext,
}

impl Pane {
    fn new(root: &Path, policy: Option<&str>) -> Self {
        let context = codex_context(root, policy);
        PreparedIncarnation::create(context.clone()).unwrap();
        let marker = PathBuf::from(session_host::session_temp_path(
            &context.tmux_session,
            "spawn_nonce",
        ));
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, &context.execution_nonce).unwrap();
        Self { context }
    }

    fn tmux(&self) -> &str {
        &self.context.tmux_session
    }

    fn nonce(&self) -> Option<String> {
        Some(self.context.execution_nonce.clone())
    }
}

fn locks() -> (
    crate::config::test_env_lock::SharedTestEnvLockGuard,
    std::sync::MutexGuard<'static, ()>,
) {
    let env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    (env, dedupe)
}

#[test]
fn settled_inputs_are_judged_once_and_unsettled_inputs_every_time() {
    let _locks = locks();
    let (root, _guards) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    let pane = Pane::new(root.path(), Some("verified"));
    settled(false);
    judged();
    for _ in 0..3 {
        assert_eq!(judge(pane.tmux()), pane.nonce());
    }
    assert_eq!(
        judged(),
        3,
        "a file written within SETTLED is read every time"
    );
    settled(true);
    for _ in 0..3 {
        assert_eq!(judge(pane.tmux()), pane.nonce());
    }
    assert_eq!(judged(), 1, "settled inputs are judged once, then reused");
    settled(false);
}
