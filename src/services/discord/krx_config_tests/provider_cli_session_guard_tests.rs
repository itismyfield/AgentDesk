use crate::services::provider_cli::registry::LaunchArtifact;
use crate::services::provider_cli::registry::save_launch_artifact;
use crate::services::provider_cli::session_guard::*;
use chrono::Utc;

#[test]
fn another_hosts_launch_reads_unknown_not_ended() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let launches = tempfile::tempdir().expect("launch root");
    let (herdr, legacy) = ("agentdesk-herdr-historical", "agentdesk-legacy-historical");
    let marker = crate::services::session_host::session_temp_path(herdr, "host_kind");
    std::fs::write(marker, "herdr").unwrap();
    for (agent, name, process) in [
        ("agent-h", Some(herdr), None),
        ("agent-t", Some(legacy), None),
        ("agent-process", None, Some(std::process::id())),
    ] {
        let artifact = LaunchArtifact {
            provider: "claude".to_string(),
            agent_id: Some(agent.to_string()),
            channel_id: None,
            session_key: name.map(str::to_owned),
            channel: "current".to_string(),
            cli_path: "/bin/claude".to_string(),
            canonical_path: "/bin/claude".to_string(),
            cli_version: "1".to_string(),
            process_id: process,
            tmux_session: name.map(str::to_owned),
            launched_at: Utc::now(),
        };
        save_launch_artifact(launches.path(), &artifact).expect("launch artifact");
    }
    let named = ["agent-h", "agent-t"];
    let agents = ["agent-h", "agent-t", "agent-process"].map(str::to_owned);
    let evaluation =
        evaluate_session_migration_guards(launches.path(), "claude", &agents, "candidate");
    let guard = |agent: &str| {
        let found = evaluation
            .guards
            .iter()
            .find(|guard| guard.agent_id == agent);
        found.expect("guard per agent").clone()
    };
    for agent in named {
        let outcome = guard(agent);
        assert_eq!(
            outcome.evidence["status"],
            "old_channel_session_host_unknown"
        );
        assert_eq!(outcome.safe_end_completed_at, None);
    }
    let process = guard("agent-process");
    assert_eq!(process.evidence["status"], "active_old_channel_session");
    assert_eq!(process.evidence["process_alive"], "true");
    assert_eq!(process.safe_end_completed_at, None);
}
