use std::path::{Path, PathBuf};

use crate::config::Config;

// Each child starts with empty LIVE and LOCAL cells, independent of other lib tests.
pub(super) fn isolated() -> Option<PathBuf> {
    const CHILD: &str = "ADK_TEST_CLUSTER_SNAPSHOT_CHILD";
    const ROOT: &str = "ADK_TEST_CLUSTER_SNAPSHOT_ROOT";
    let test = std::thread::current().name().unwrap().to_string();
    if std::env::var(CHILD).ok().as_deref() == Some(test.as_str()) {
        return Some(PathBuf::from(std::env::var_os(ROOT).unwrap()));
    }
    let root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture", "--test-threads=1"])
        .env(CHILD, &test)
        .env(ROOT, root.path())
        .env("AGENTDESK_ROOT_DIR", root.path())
        .env("AGENTDESK_CONFIG", root.path().join("disk.yaml"))
        .env_remove("ADK_INTAKE_ROUTING_MODE")
        .env_remove("AGENTDESK_CLUSTER_API_BASE_URL")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{test}: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
    None
}

pub(super) fn write_disk_config(root: &Path, config: &Config) {
    let mut config = config.clone();
    config.data.dir = root.join("data");
    std::fs::write(
        root.join("disk.yaml"),
        serde_yaml::to_string(&config).unwrap(),
    )
    .unwrap();
}

#[test]
fn routing_before_snapshot_keeps_unknown_owner_authority_fence() {
    use super::intake_routing_config::{IntakeRoutingMode, OwnerAuthorityChannelOptIn};

    let Some(root) = isolated() else { return };
    let mut disk = Config::default();
    disk.cluster.intake_routing.enabled = true;
    disk.cluster.intake_routing.mode = crate::config::ClusterIntakeRoutingMode::Enforce;
    disk.cluster.intake_routing.owner_authority_channel_ids = vec!["42".into()];
    write_disk_config(&root, &disk);
    assert!(crate::config_live_reload::current().is_none());
    let effective = super::intake_routing_config::effective_intake_routing_config();
    assert_eq!(effective.mode, IntakeRoutingMode::Disabled);
    assert!(!effective.owner_authority_config_known);
    assert_eq!(
        effective.owner_authority_channel_opt_in("42"),
        OwnerAuthorityChannelOptIn::Unknown
    );
}
