use chrono::Utc;
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::registry::{SmokeCheckStatus, SmokeChecks, SmokeResult};

const SMOKE_TIMEOUT: Duration = Duration::from_secs(10);

fn version_check(provider: &str, binary: &str, canonical_path: &str) -> SmokeCheckStatus {
    if !crate::config::test_instance::environment::provider_resolution_allowed(provider)
        .unwrap_or(false)
    {
        return SmokeCheckStatus::Failed;
    }
    let mut command = if provider == "claude" {
        match crate::services::claude_command::ClaudeCommandBuilder::for_version_smoke(
            binary,
            canonical_path,
        )
        .into_command()
        {
            Ok(command) => command,
            Err(_) => return SmokeCheckStatus::Failed,
        }
    } else {
        let mut command = Command::new(binary);
        crate::services::platform::augment_exec_path(&mut command, canonical_path);
        command
    };
    command
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    match crate::services::process::status_within(command, SMOKE_TIMEOUT) {
        Ok(status) if status.success() => SmokeCheckStatus::Ok,
        _ => SmokeCheckStatus::Failed,
    }
}

/// Run smoke checks against `binary_path` for `provider`/`channel`.
///
/// The `version` check requires the binary to be executable. Every other check needs an
/// authenticated live session, so it is reported as `Skipped` instead of spending one.
pub fn run_smoke(
    provider: &str,
    channel: &str,
    binary_path: &str,
    canonical_path: &str,
) -> SmokeResult {
    let version = version_check(provider, binary_path, canonical_path);
    let overall_status = if matches!(version, SmokeCheckStatus::Failed) {
        "failed"
    } else {
        "partial"
    };
    let checks = SmokeChecks {
        version,
        auth: SmokeCheckStatus::Skipped,
        simple: SmokeCheckStatus::Skipped,
        structured: SmokeCheckStatus::Skipped,
        stream: SmokeCheckStatus::Skipped,
        resume: SmokeCheckStatus::Skipped,
        cancel: SmokeCheckStatus::Skipped,
    };

    let mut evidence = HashMap::new();
    evidence.insert("binary_path".to_string(), binary_path.to_string());
    evidence.insert("canonical_path".to_string(), canonical_path.to_string());

    SmokeResult {
        provider: provider.to_string(),
        channel: channel.to_string(),
        candidate_path: binary_path.to_string(),
        canonical_path: canonical_path.to_string(),
        checks,
        overall_status: overall_status.to_string(),
        evidence,
        checked_at: Utc::now(),
    }
}

/// Returns `true` when the smoke result is acceptable for promotion gating.
/// The version check must be `Ok`; everything else may be `Skipped`.
pub fn smoke_passed(result: &SmokeResult) -> bool {
    matches!(result.checks.version, SmokeCheckStatus::Ok)
        && !matches!(result.overall_status.as_str(), "failed")
}
