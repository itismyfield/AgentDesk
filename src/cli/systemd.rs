use crate::config;
use std::path::{Path, PathBuf};

pub(super) fn systemctl_user(args: &[&str]) -> bool {
    if config::test_instance::environment::refuse_service_management().is_err() {
        return false;
    }
    std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .is_ok_and(|status| status.success())
}

fn wsl_follow_root() -> Option<PathBuf> {
    if !cfg!(target_os = "linux")
        || config::test_instance::environment::refuse_service_management().is_err()
    {
        return None;
    }
    config::runtime_root().filter(|root| root.join("config/wsl-follow.env").is_file())
}

fn request_wsl_follow() -> Result<(), String> {
    if systemctl_user(&["--no-block", "start", "agentdesk-wsl-follow.service"]) {
        Ok(())
    } else {
        Err("failed to request WSL release update".into())
    }
}

pub(super) fn follow_held_binary(path: &Path) {
    if wsl_follow_root().is_some_and(|root| root.join("bin/agentdesk") == path)
        && let Err(error) = request_wsl_follow()
    {
        eprintln!("  ⚠ {error}");
    }
}

pub(super) fn check_wsl_restart() -> Result<(), String> {
    let Some(root) = wsl_follow_root() else {
        return Ok(());
    };
    let check = std::process::Command::new(root.join("bin/agentdesk"))
        .args(["dcserver", "--check-schema"])
        .output()
        .map_err(|error| format!("cannot check installed WSL binary: {error}"))?;
    match (
        check.status.success(),
        String::from_utf8_lossy(&check.stdout).trim(),
    ) {
        (true, "compatible") => Ok(()),
        (true, "schema_ahead") => {
            request_wsl_follow()?;
            Err("schema ahead of binary: WSL update requested, restart deferred".into())
        }
        _ => Err("cannot verify WSL database migrations, restart deferred".into()),
    }
}
