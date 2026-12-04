//! Installed reader policy through the real host, with one BOOT per child process.

use super::*;
#[path = "archived_host_tests.rs"]
mod archived_host;
#[path = "current_host_tests.rs"]
mod current_host;
use crate::services::tui_o::channel_policy;
use crate::services::tui_o::store::rotation::{Boundary, SourceLink};
use crate::services::tui_o::store::spool::source_key;

const CHILD: &str = "ADK_TEST_READERS_HOST_BOOT_CHILD";

fn child_command(name: &str, root: &Path) -> std::process::Command {
    let qualified = name.split_once("::").unwrap().1;
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", qualified, "--nocapture"])
        .env(CHILD, name)
        .env("AGENTDESK_ROOT_DIR", root);
    command
}

fn child_case(name: &str) -> bool {
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let root = tempfile::tempdir().unwrap();
    let output = child_command(name, root.path()).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("1 passed; 0 failed; 0 ignored;"),
        "{stdout}"
    );
    false
}

fn install_boot(on: bool) {
    let mut writer = serde_json::json!({"channels": [CHANNEL]});
    if on {
        writer["dormant_channels"] = serde_json::json!([CHANNEL]);
    }
    let config = serde_json::from_value(serde_json::json!({
        "server": {}, "tui_o": {"writer": writer},
        "agents": [{"id": "readers", "name": "Readers", "channels": {
            "claude": {"id": CHANNEL.to_string(), "runtime": "tui"}
        }}]
    }))
    .unwrap();
    channel_policy::install(&config).unwrap();
    crate::config_live_reload::install(config);
    assert!(
        channel_policy::boot()
            .unwrap()
            .selected_for_test()
            .contains(&CHANNEL)
    );
}

fn logged(seq: u64, old: Option<&SourceId>, new: &SourceId) -> Vec<u8> {
    logged_on(CHANNEL, seq, old, new)
}

fn logged_on(channel: u64, seq: u64, old: Option<&SourceId>, new: &SourceId) -> Vec<u8> {
    let event = p5::BindingEvent {
        seq,
        channel_id: channel,
        provider: "claude".into(),
        tmux_session: "readers-host".into(),
        execution_nonce: None,
        old: old.cloned(),
        new: p5::BindingTarget::Source(new.clone()),
        cause: p5::BindingCause::Startup,
        parent_hint: None,
        evidence: p5::BindingEvidence {
            hook_event: None,
            received_at: Utc::now(),
        },
        committed_at: Utc::now(),
    };
    let mut bytes = serde_json::to_vec(&event).unwrap();
    bytes.push(b'\n');
    bytes
}
