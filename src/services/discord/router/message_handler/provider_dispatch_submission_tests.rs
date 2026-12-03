#![cfg(unix)]
//! Intake persists the submission boundary before the provider runs. A refused fence holds the
//! prompt at the producer and bridge.

use super::super::*;
use crate::services::discord::inflight::{SubmissionPhase, fault};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;

/// The Discord, API and workspace fixtures every cell of one creator shares.
struct Fixture<'a> {
    mock: &'a discord_mock::DiscordMockState,
    api: &'a crate::services::discord::admin_host_guard::tests::Recorder,
    shared: &'a Arc<SharedData>,
    workspace: &'a std::path::Path,
}

type OwnerReport = (
    u64,
    std::path::PathBuf,
    tokio::sync::oneshot::Sender<Option<crate::services::discord::inflight::ManagedSubmission>>,
);
pub(super) static D1_OWNER: std::sync::Mutex<Option<OwnerReport>> = std::sync::Mutex::new(None);

pub(super) fn observe_owner(
    channel: u64,
    submission: Option<&crate::services::discord::inflight::ManagedSubmission>,
    prompt: &str,
) {
    let mut probe = D1_OWNER.lock().unwrap();
    if probe.as_ref().is_some_and(|(id, _, _)| *id == channel) {
        let (_, renderer, sender) = probe.take().unwrap();
        std::fs::write(renderer.join("expected"), prompt).unwrap();
        let _ = sender.send(submission.cloned());
    }
}

/// A one-agent config for the real creators, with a fake Claude binary that never starts.
pub(super) fn d1_fixture_config(
    f: &crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture,
    ids: &[u64],
) -> (Vec<crate::config::TestEnvVarGuard>, crate::config::Config) {
    use crate::config::TestEnvVarGuard as Env;
    use std::os::unix::fs::PermissionsExt;
    let path = f.root.path().join("cg-d1-fixture.yaml");
    let bindings = ids.iter().enumerate().map(|(index, id)| format!("  - id: cg-d1-{index}\n    name: cg-d1-{index}\n    channels:\n      claude: {{id: '{id}', runtime: tui}}\n")).collect::<String>();
    let data = serde_json::to_string(&f.root.path().join("data")).unwrap();
    let yaml = format!(
        "server: {{}}\ndata: {{dir: {data}}}\ncluster: {{instance_id: cg-d1}}\nproviders:\n  claude: {{runtime: tui}}\nagents:\n{bindings}"
    );
    std::fs::write(&path, &yaml).unwrap();
    let fake = f.root.path().join("claude-fixture");
    std::fs::write(&fake, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let env = vec![
        Env::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &path),
        Env::set_path_after_shared_test_env_lock("CLAUDE_CONFIG_DIR", f.root.path()),
        Env::set_path_after_shared_test_env_lock("AGENTDESK_CLAUDE_PATH", &fake),
    ];
    (env, serde_yaml::from_str(&yaml).unwrap())
}

/// Stamps the markers and incarnation a spawned Claude pane `name` would carry.
pub(super) fn d1_execution_proof(
    name: &str,
    channel: u64,
) -> crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation {
    use crate::services::tmux_common as tc;
    use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
    std::fs::create_dir_all(
        std::path::Path::new(&tc::session_temp_path(name, "proof"))
            .parent()
            .unwrap(),
    )
    .unwrap();
    tc::write_tmux_owner_marker(name).unwrap();
    tc::host_marker::record_tmux_host_marker(name);
    tc::write_tmux_runtime_kind_marker(
        name,
        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
    )
    .unwrap();
    let sid = uuid::Uuid::new_v4().to_string();
    let prepared =
        PreparedIncarnation::prepare("claude", name, Some(channel), Some(&sid), false).unwrap();
    prepared
        .finish_spawn(
            crate::services::tmux_common::spawn_markers::stamp_spawn_markers(name, Some(&prepared)),
        )
        .unwrap();
    prepared
}

/// The child inherits this process's environment, so no env fixture may change it meanwhile.
pub(super) fn creator_child(test: &str) -> bool {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    crate::services::discord::admin_host_guard::tests::api_child(test)
}

