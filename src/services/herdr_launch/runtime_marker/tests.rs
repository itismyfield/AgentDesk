use super::*;
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record};
use crate::services::session_host;

const NONCE: &str = "11111111111111111111111111111111";

struct Rig {
    owner: HostedOwner,
    _namespace: crate::config::TestEnvVarGuard,
    _temp: crate::config::TestEnvVarGuard,
    _root: crate::config::TestRuntimeRootGuard,
}
impl Rig {
    fn new() -> Self {
        Self::of("codex")
    }
    fn of(provider: &str) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let temp = crate::config::test_env::kept_test_tmpdir("herdr-runtime-marker");
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let temp_guard = set("TMPDIR", &temp);
        let namespace = set("TMUX_TMPDIR", &root.path().canonicalize().unwrap());
        let mut owner = owner("698069001");
        owner.provider = provider.into();
        owner.logical_key = format!("{provider}-marker-fixture");
        owner.runtime_root = root.path().display().to_string();
        let rig = Self {
            owner,
            _namespace: namespace,
            _temp: temp_guard,
            _root: root,
        };
        rig.write("host_kind", "herdr");
        rig.write("spawn_nonce", NONCE);
        rig.write(tc::TMUX_RUNTIME_KIND_TEMP_EXT, &format!("{provider}_tui"));
        rig
    }
    fn path(&self, ext: &str) -> PathBuf {
        session_host::session_temp_path(&self.owner.logical_key, ext).into()
    }
    fn write(&self, ext: &str, value: &str) {
        std::fs::write(self.path(ext), value).unwrap();
    }
    fn retired(&self) -> HostedExecution {
        let mut execution = record(&self.owner, NONCE, HostedState::Retired);
        execution.expected.as_mut().unwrap().binding_provider = self.owner.provider.clone();
        execution
    }
    fn runtime(&self) -> String {
        std::fs::read_to_string(self.path(tc::TMUX_RUNTIME_KIND_TEMP_EXT)).unwrap()
    }
}

#[tokio::test]
async fn i8069_retired_cleans_only_runtime_hint_and_both_locations() {
    let rig = Rig::new();
    let legacy = PathBuf::from(session_host::legacy_tmp_session_path(
        &rig.owner.logical_key,
        tc::TMUX_RUNTIME_KIND_TEMP_EXT,
    ));
    std::fs::write(&legacy, "codex_tui\n").unwrap();
    crate::services::session_backend::insert_process_session(
        &rig.owner.logical_key,
        crate::services::session_backend::SessionHandle::TestProcess {
            pid: 42,
            alive: std::sync::Arc::new(true.into()),
        },
    );
    let cleared = clear_retired(&rig.retired()).await;
    crate::services::session_backend::remove_process_session(&rig.owner.logical_key);
    cleared.unwrap();
    assert!(!rig.path(tc::TMUX_RUNTIME_KIND_TEMP_EXT).exists());
    assert!(
        !legacy.exists(),
        "legacy fallback must not resurrect the hint"
    );
    assert_eq!(
        std::fs::read_to_string(rig.path("spawn_nonce")).unwrap(),
        NONCE
    );
    assert_eq!(
        std::fs::read_to_string(rig.path("host_kind")).unwrap(),
        "herdr"
    );
    clear_retired(&rig.retired()).await.unwrap();
}

#[tokio::test]
async fn i8069_live_herdr_and_successor_markers_are_preserved() {
    let rig = Rig::new();
    for state in [HostedState::Pending, HostedState::Bound] {
        let mut live = rig.retired();
        live.state = state;
        assert!(clear_retired(&live).await.is_err());
        assert_eq!(rig.runtime(), "codex_tui");
    }
    rig.write("spawn_nonce", "22222222222222222222222222222222");
    assert!(clear_retired(&rig.retired()).await.is_err());
    assert_eq!(rig.runtime(), "codex_tui");
}

#[tokio::test(flavor = "multi_thread")]
async fn i8069_successor_publication_wins_before_old_cleanup_source_lock() {
    let rig = Rig::new();
    let ready = std::sync::Arc::new(std::sync::Barrier::new(2));
    let release = std::sync::Arc::new(std::sync::Barrier::new(2));
    let (logical, started, finish) = (
        rig.owner.logical_key.clone(),
        ready.clone(),
        release.clone(),
    );
    let publisher = std::thread::spawn(move || {
        session_host::with_tmux_source_authority(&logical, |_| {
            started.wait();
            finish.wait();
            std::fs::write(
                session_host::session_temp_path(&logical, "spawn_nonce"),
                "successor-nonce",
            )
            .unwrap();
        });
    });
    ready.wait();
    let old = rig.retired();
    let cleanup = tokio::spawn(async move { clear_retired(&old).await });
    release.wait();
    crate::test_support::wait::join_within(publisher, crate::test_support::wait::WAIT_CAP);
    assert!(cleanup.await.unwrap().is_err());
    assert_eq!(rig.runtime(), "codex_tui");
    assert_eq!(
        std::fs::read_to_string(rig.path("spawn_nonce")).unwrap(),
        "successor-nonce"
    );
}

#[tokio::test]
async fn i8069_foreign_host_runtime_and_unreadable_marker_are_preserved() {
    let rig = Rig::new();
    for host in ["tmux", "process", "unknown-host"] {
        rig.write("host_kind", host);
        assert!(clear_retired(&rig.retired()).await.is_err());
        assert_eq!(rig.runtime(), "codex_tui");
    }
    rig.write("host_kind", "herdr");
    for runtime in ["claude_tui", "legacy_tmux_wrapper", "unknown-runtime"] {
        rig.write(tc::TMUX_RUNTIME_KIND_TEMP_EXT, runtime);
        assert!(clear_retired(&rig.retired()).await.is_err());
        assert_eq!(rig.runtime(), runtime);
    }
    let runtime = rig.path(tc::TMUX_RUNTIME_KIND_TEMP_EXT);
    std::fs::remove_file(&runtime).unwrap();
    std::fs::create_dir(&runtime).unwrap();
    assert!(clear_retired(&rig.retired()).await.is_err());
    assert!(runtime.is_dir());
}

#[tokio::test]
async fn i8069_foreign_legacy_fallback_keeps_canonical_runtime_too() {
    let rig = Rig::new();
    let legacy = PathBuf::from(session_host::legacy_tmp_session_path(
        &rig.owner.logical_key,
        tc::TMUX_RUNTIME_KIND_TEMP_EXT,
    ));
    std::fs::write(&legacy, "legacy_tmux_wrapper").unwrap();
    assert!(clear_retired(&rig.retired()).await.is_err());
    assert_eq!(rig.runtime(), "codex_tui");
    assert_eq!(
        std::fs::read_to_string(legacy).unwrap(),
        "legacy_tmux_wrapper"
    );
}

#[tokio::test]
async fn i8069_fresh_claim_clears_before_provider_and_keeps_new_nonce() {
    let rig = Rig::new();
    let fence = RuntimeHintFence::acquire(&rig.owner.logical_key).unwrap();
    clear_fresh(&rig.owner, NONCE, &fence).unwrap();
    assert!(!rig.path(tc::TMUX_RUNTIME_KIND_TEMP_EXT).exists());
    assert_eq!(
        std::fs::read_to_string(rig.path("spawn_nonce")).unwrap(),
        NONCE
    );
}

#[tokio::test]
async fn late_old_nonce_cleanup_keeps_new_marker_and_admission() {
    use crate::services::tui_prompt_dedupe as dedupe;
    const NEW: &str = "22222222222222222222222222222222";
    let rig = Rig::of("claude");
    let logical = rig.owner.logical_key.clone();
    assert!(clear_retired(&rig.retired()).await.is_ok());
    assert!(!rig.path(tc::TMUX_RUNTIME_KIND_TEMP_EXT).exists());
    rig.write("spawn_nonce", NEW);
    rig.write(tc::TMUX_RUNTIME_KIND_TEMP_EXT, "claude_tui");
    dedupe::install_herdr_execution(&logical, NEW);
    dedupe::admit_herdr_execution(&logical, NEW);
    assert!(clear_retired(&rig.retired()).await.is_err());
    assert_eq!(rig.runtime(), "claude_tui");
    assert!(dedupe::herdr_claim_admission(&logical, true).is_ok());
}
