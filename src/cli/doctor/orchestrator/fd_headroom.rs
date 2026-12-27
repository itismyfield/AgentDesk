use super::{
    Check, CheckGroup, CheckTemplate,
    fd_usage::{fd_usage_near_limit, fd_usage_percent},
};
use crate::cli::dcserver;
use serde::Serialize;
use serde_json::json;
use std::path::PathBuf;
use std::process::Command;

pub(super) const FD_HEADROOM_WARN_PERCENT: u64 = 80;
pub(super) const FD_HEADROOM_WARN_REMAINING: u64 = 64;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum FdLimitValue {
    Unlimited,
    Unknown,
    #[serde(untagged)]
    Finite(u64),
}

#[derive(Serialize)]
struct FdUsageSample {
    process: &'static str,
    pid: u32,
    open_files: u64,
    soft_limit: FdLimitValue,
    limit_source: &'static str,
    usage_percent: Option<u64>,
}

fn command_stdout(command: &mut Command) -> Option<String> {
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_fd_limit_value(value: &str) -> Option<FdLimitValue> {
    if value.eq_ignore_ascii_case("unlimited") {
        return Some(FdLimitValue::Unlimited);
    }
    value.parse::<u64>().ok().map(FdLimitValue::Finite)
}

fn read_launchctl_maxfiles_limit() -> Option<(FdLimitValue, FdLimitValue)> {
    let stdout = command_stdout(Command::new("launchctl").args(["limit", "maxfiles"]))?;
    stdout.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        if parts.next()? != "maxfiles" {
            return None;
        }
        let soft = parse_fd_limit_value(parts.next()?)?;
        let hard = parse_fd_limit_value(parts.next()?)?;
        Some((soft, hard))
    })
}

fn launchagent_plist_nofile_limit(label: &str) -> Option<u64> {
    let plist_path = PathBuf::from(std::env::var_os("HOME")?)
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    command_stdout(
        Command::new("/usr/libexec/PlistBuddy")
            .args(["-c", "Print :SoftResourceLimits:NumberOfFiles"])
            .arg(plist_path),
    )?
    .trim()
    .parse()
    .ok()
}

fn open_file_count_for_pid(pid: u32) -> Option<u64> {
    let stdout = command_stdout(Command::new("lsof").args(["-nP", "-p", &pid.to_string()]))?;
    Some(
        stdout
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().nth(3))
            .filter(|fd| fd.starts_with(|c: char| c.is_ascii_digit()))
            .count() as u64,
    )
}

fn fd_limit_display(limit: FdLimitValue) -> String {
    match limit {
        FdLimitValue::Finite(value) => value.to_string(),
        FdLimitValue::Unlimited => "unlimited".to_string(),
        FdLimitValue::Unknown => "unknown".to_string(),
    }
}

fn fd_sample_detail(sample: &FdUsageSample) -> String {
    let limit = fd_limit_display(sample.soft_limit);
    match sample.usage_percent {
        Some(percent) => format!(
            "{} pid {} uses {}/{} open files ({}%, source={})",
            sample.process, sample.pid, sample.open_files, limit, percent, sample.limit_source
        ),
        None => format!(
            "{} pid {} uses {} open files (limit={}, source={})",
            sample.process, sample.pid, sample.open_files, limit, sample.limit_source
        ),
    }
}

pub(super) fn check_file_descriptor_headroom() -> Check {
    let label = dcserver::current_dcserver_launchd_label();
    let launchd_limit = read_launchctl_maxfiles_limit();
    let launchd_job_loaded = dcserver::is_launchd_job_loaded(&label);
    let plist_nofile_limit = launchagent_plist_nofile_limit(&label);
    let (soft, hard) = launchd_limit.unwrap_or((FdLimitValue::Unknown, FdLimitValue::Unknown));
    let (soft_limit, limit_source) = match (launchd_job_loaded, plist_nofile_limit) {
        (true, Some(limit)) => (FdLimitValue::Finite(limit), "launchd_plist"),
        _ => (soft, "launchctl_maxfiles"),
    };
    let mut samples = Vec::new();
    for pid in dcserver::dcserver_instance_pids() {
        if let Some(open_files) = open_file_count_for_pid(pid) {
            samples.push(FdUsageSample {
                process: "dcserver",
                pid,
                open_files,
                soft_limit,
                limit_source,
                usage_percent: match soft_limit {
                    FdLimitValue::Finite(limit) => Some(fd_usage_percent(open_files, limit)),
                    _ => None,
                },
            });
        }
    }
    let tmpl = CheckTemplate::new(
        "file_descriptor_headroom",
        CheckGroup::Core,
        "File Descriptor Headroom",
    )
    .with_evidence(json!({
        "launchctl_maxfiles_soft": soft,
        "launchctl_maxfiles_hard": hard,
        "launchd_job_loaded": launchd_job_loaded,
        "plist_soft_number_of_files": plist_nofile_limit,
        "warn_percent": FD_HEADROOM_WARN_PERCENT,
        "warn_remaining": FD_HEADROOM_WARN_REMAINING,
        "samples": samples,
    }));

    if launchd_limit.is_none() {
        return tmpl
            .warn(
                "launchctl maxfiles limit unavailable",
                "macOS launchd 한도를 읽을 수 없어 dcserver FD 사용량을 한도와 비교하지 못했습니다.",
            )
            .with_expected_actual("launchctl limit maxfiles readable", "unavailable")
            .with_next_steps(vec!["launchctl limit maxfiles".to_string()]);
    }

    let pressured: Vec<_> = samples
        .iter()
        .filter(|sample| match soft_limit {
            FdLimitValue::Finite(limit) => fd_usage_near_limit(sample.open_files, limit),
            _ => false,
        })
        .map(fd_sample_detail)
        .collect();
    if !pressured.is_empty() {
        let detail = pressured.join("; ");
        return tmpl
            .warn(
                detail.clone(),
                "If the file descriptor count is close to the soft limit, dcserver may fail to open files or spawn processes with EMFILE (os error 24). Increase SoftResourceLimits:NumberOfFiles in the launchd plist and restart dcserver.",
            )
            .with_expected_actual(
                format!(
                    "all sampled processes below {FD_HEADROOM_WARN_PERCENT}% usage and more than {FD_HEADROOM_WARN_REMAINING} FDs remaining"
                ),
                detail,
            )
            .with_next_steps(vec![
                format!(
                    "/usr/libexec/PlistBuddy -c 'Print :SoftResourceLimits:NumberOfFiles' ~/Library/LaunchAgents/{label}.plist"
                ),
                "launchctl limit maxfiles".to_string(),
                "reload the launchd service after raising the limit".to_string(),
            ]);
    }

    let detail = match samples.iter().max_by_key(|sample| sample.usage_percent) {
        Some(sample) => fd_sample_detail(sample),
        None => format!(
            "launchctl maxfiles soft={}, no dcserver process samples",
            fd_limit_display(soft)
        ),
    };

    tmpl.ok(detail)
        .with_expected_actual("fd usage below warning threshold", "ok")
}
