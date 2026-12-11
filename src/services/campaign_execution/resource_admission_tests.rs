use super::*;

fn probe_with_descendant(root: &Path) -> std::path::PathBuf {
    let probe = root.join("probe.sh");
    std::fs::write(
        &probe,
        "/bin/sleep 20 &\nprintf '%s %s\\n' \"$$\" \"$!\" > \"$ADK_REPO/pids\"\nwait\n",
    )
    .unwrap();
    probe
}

fn no_probe_descendant_remains(root: &Path) {
    use crate::services::process::{ProcessIdentity, kill_pid_tree_if_identity_matches};

    let live = std::fs::read_to_string(root.join("pids"))
        .unwrap()
        .split_whitespace()
        .map(|pid| pid.parse::<u32>().unwrap())
        .filter(|pid| {
            let output = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            output.status.success()
                && !String::from_utf8_lossy(&output.stdout)
                    .trim_start()
                    .starts_with('Z')
        })
        .collect::<Vec<_>>();
    for &pid in &live {
        kill_pid_tree_if_identity_matches(pid, ProcessIdentity::capture(pid));
    }
    assert!(
        live.is_empty(),
        "headroom returned with live probe processes: {live:?}"
    );
}

#[tokio::test]
async fn m4_regression_headroom_timeout_terminates_the_probe_descendant() {
    let tmp = tempfile::tempdir().unwrap();
    let probe = probe_with_descendant(tmp.path());
    assert_eq!(
        wait_for_headroom(tmp.path(), &probe, Duration::from_secs(1)).await,
        ResourceAdmission::WaitingForHeadroom
    );
    no_probe_descendant_remains(tmp.path());
}
