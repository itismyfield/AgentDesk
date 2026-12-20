//! The launch an effort restart owes resumes exactly the thread it ended, once.
use super::greeting::{ended_source, launch_owing, retired};
use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
use crate::services::codex::herdr_turn::restart_intent::EffortResume;
use crate::services::session_host;

pub(super) fn owed(native: &str, retired_nonce: &str, required: bool) -> Option<EffortResume> {
    Some(EffortResume {
        operation: "effort-operation".into(),
        native_session: native.into(),
        retired_nonce: retired_nonce.into(),
        required,
    })
}

fn nonce(row: &HostedRecord) -> String {
    match row {
        HostedRecord::Known(record) => record.execution_nonce.clone(),
        _ => unreachable!("fixture rows are known"),
    }
}

#[tokio::test]
async fn effort_restart_resumes_the_ended_thread_while_an_older_cursor_drains() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let source = ended_source(true, true);
    let row = retired();
    let launch = launch_owing(&row, false, owed(&source.session_id, &nonce(&row), true))
        .expect("the ended execution has its own captured cursor");
    assert!(launch.resume);
    assert_eq!(
        launch.expected_native_session_id.as_deref(),
        Some(source.session_id.as_str())
    );
    let start = launch.resume_start.unwrap();
    assert_eq!(
        (start.path, start.dev, start.ino),
        (source.path, source.dev, source.ino)
    );
}

#[tokio::test]
async fn effort_restart_launch_refuses_another_thread_before_any_pane() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    ended_source(true, false);
    let row = retired();
    let other = uuid::Uuid::new_v4().to_string();
    for required in [false, true] {
        let refused = launch_owing(&row, false, owed(&other, &nonce(&row), required));
        assert!(
            refused.is_err(),
            "a live cursor naming another thread neither resumes it nor falls back to fresh"
        );
    }
}

#[tokio::test]
async fn effort_resume_is_spent_once_another_execution_retired() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let source = ended_source(true, false);
    let row = retired();
    let stale = launch_owing(
        &row,
        false,
        owed(&source.session_id, "another-nonce", false),
    )
    .expect("a spent idle resume launches as before");
    assert!(
        !stale.resume && stale.expected_native_session_id.is_none(),
        "an old restart's resume never takes over a later execution's retired row"
    );
    let waiting = launch_owing(&row, false, owed(&source.session_id, "another-nonce", true));
    assert!(
        waiting.is_err(),
        "a waiting continuation never runs on a thread its restart did not end"
    );
}

#[tokio::test]
async fn effort_resume_without_its_boundary_never_launches_fresh() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let row = retired();
    let bare = launch_owing(&row, false, owed("any-thread", &nonce(&row), false));
    assert!(bare.is_err(), "no O cursor proves the ended thread");
}

#[tokio::test]
async fn restart_greeting_can_start_fresh_when_idle_resume_has_no_boundary() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let source = ended_source(false, false);
    let row = retired();
    let launch = launch_owing(&row, true, owed(&source.session_id, &nonce(&row), false))
        .expect("the greeting can recover without resuming an uncaptured tail");
    assert!(!launch.resume);
    assert!(launch.expected_native_session_id.is_none());
}

#[tokio::test]
async fn restart_greeting_resumes_under_its_own_operation_despite_idle_resume() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let source = ended_source(true, false);
    let row = retired();
    let launch = launch_owing(&row, true, owed(&source.session_id, &nonce(&row), false)).unwrap();
    assert!(launch.resume);
    assert_eq!(launch.expected_native_session_id, Some(source.session_id));
    assert_eq!(launch.resume_start.unwrap().operation, "restart-operation");
}

/// The pane command `fresh_launch` prepares for a resume incarnation: the rendered argv resumes
/// the exact thread with the saved level, and the new execution's later prompts keep its options.
#[tokio::test]
async fn an_effort_resume_launch_renders_the_exact_thread_with_the_saved_level() {
    use crate::services::tui_prompt_dedupe::binding_context::{
        self, PreparedIncarnation, ResumeStart,
    };
    use std::os::unix::fs::MetadataExt;
    const SESSION: &str = "019e660d-4859-7522-9cee-8ba7c4e7c745";
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (root, _env) = binding_context::tests::fixture_after_shared_test_env_lock();
    let _tmux = binding_context::tests::fake_tmux(root.path());
    let _endpoint_lock = crate::services::claude_tui::hook_server::ENDPOINT_TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let _endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
        "http://127.0.0.1:9".into(),
    );
    let owner = super::greeting::owner();
    let logical = owner.logical_key.clone();
    let channel = Some(8_128_002);
    let sessions = Some(root.path().join("sessions"));
    let mut prepared =
        PreparedIncarnation::prepare_at("codex", &logical, channel, Some(SESSION), true, sessions)
            .unwrap();
    let source = root.path().join("rollout.jsonl");
    std::fs::write(&source, b"{}\n").unwrap();
    let meta = std::fs::metadata(&source).unwrap();
    prepared.context.resume_start = Some(ResumeStart {
        operation: "effort-operation".into(),
        path: source,
        dev: meta.dev(),
        ino: meta.ino(),
        offset: meta.len(),
    });
    let launchable = crate::services::codex::CodexHerdrLaunchable::for_tests("/usr/bin/true");
    let overlay = crate::services::provider_auth_profile::ProviderAuthOverlay::default_for(
        crate::services::provider::ProviderKind::Codex,
    );
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1/unused")
        .unwrap();
    let working = root.path().display().to_string();
    let turn = crate::services::codex::herdr_turn::CodexHerdrTurn {
        pool: &pool,
        owner,
        channel_id: 8_128_002,
        endpoint: crate::services::herdr_launch::HerdrLaunchEndpoint {
            execution_node: "test".into(),
            config_key: "test".into(),
            socket_addr: "/test/herdr.sock".into(),
            herdr_session: "test".into(),
        },
        row: None,
        prompt: "continue",
        working_dir: &working,
        system_prompt: None,
        allowed_tools: &[],
        model: None,
        effort: Some("ultra"),
        fast_mode: None,
        goals: None,
        compact_token_limit: None,
        cancel: None,
        bootstrap: false,
    };
    crate::services::codex::herdr_turn::pane_command_for_test(
        &turn,
        &prepared,
        (&launchable, &overlay, root.path()),
    )
    .expect("an effort resume passes the exact resume validator");
    let script = session_host::session_temp_path(&logical, "sh");
    let rendered = std::fs::read_to_string(script).unwrap();
    let exec = rendered.lines().find(|l| l.starts_with("exec ")).unwrap();
    let resume = exec.find("resume").expect("the pane resumes");
    let selector = exec
        .rfind(SESSION)
        .expect("the pane names the ended thread");
    assert!(resume < selector, "resume <thread>: {exec}");
    assert!(
        exec.contains("model_reasoning_effort"),
        "the saved level is launched: {exec}"
    );
    assert!(
        exec.contains("ultra"),
        "the saved level is launched: {exec}"
    );
    assert!(
        !exec.contains("--last") && !exec.contains("fork"),
        "no other thread is picked: {exec}"
    );
    crate::services::codex::herdr_turn::options_kept_for_test(
        &turn,
        &prepared.context.execution_nonce,
    )
    .expect("later prompts of the resumed execution keep its launch options");
}
