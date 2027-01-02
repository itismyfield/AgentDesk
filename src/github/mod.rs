pub mod issue_format;
pub mod sync;

use crate::services::platform::binary_resolver::{
    resolve_binary_with_login_shell, runtime_command,
};
use regex::Regex;
use sqlx::{PgPool, Row};
use std::fs::File;
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GH_PATH_OVERRIDE_ENV: &str = "AGENTDESK_GH_PATH";

type GitHubFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait GitHubAdapter: Send + Sync {
    fn run_async<'a>(
        &'a self,
        args: Vec<String>,
        timeout: Duration,
        timeout_context: String,
    ) -> GitHubFuture<'a, Result<String, String>>;
}

struct GhCliAdapter;

static GH: GhCliAdapter = GhCliAdapter;

fn gh_path_with(
    override_path: Option<std::ffi::OsString>,
    resolve: impl FnOnce() -> Option<String>,
) -> Option<String> {
    override_path
        .filter(|p| !p.is_empty())
        .map(|path| PathBuf::from(path).to_string_lossy().into_owned())
        .or_else(resolve)
}

fn gh_command() -> Result<std::process::Command, String> {
    let gh = gh_path_with(std::env::var_os(GH_PATH_OVERRIDE_ENV), || {
        resolve_binary_with_login_shell("gh")
    })
    .ok_or_else(|| "gh CLI is not available".to_string())?;
    let powershell = cfg!(windows)
        && std::path::Path::new(&gh)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("ps1"));
    let mut command = runtime_command(if powershell { "pwsh" } else { gh.as_str() })
        .map_err(|e| format!("gh CLI is not available: {e}"))?;
    if powershell {
        command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", &gh]);
    }
    Ok(command)
}

pub(crate) fn gh_installed() -> bool {
    gh_command().is_ok()
}

pub(crate) async fn gh_process() -> Result<tokio::process::Command, String> {
    let command = tokio::task::spawn_blocking(gh_command)
        .await
        .map_err(|error| format!("gh command: {error}"))??;
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    Ok(command)
}

fn gh_output(output: std::process::Output) -> Result<String, String> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "gh exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }

    String::from_utf8(output.stdout).map_err(|e| format!("invalid utf8 from gh: {e}"))
}

async fn run_gh(
    args: &[impl AsRef<std::ffi::OsStr>],
    limit: Option<(Duration, String)>,
) -> Result<String, String> {
    gh_output(run_gh_output(args, limit).await?)
}

async fn run_gh_output(
    args: &[impl AsRef<std::ffi::OsStr>],
    limit: Option<(Duration, String)>,
) -> Result<std::process::Output, String> {
    let mut command = gh_process().await?;
    command.args(args);
    let output = match limit {
        Some((timeout, context)) => tokio::time::timeout(timeout, command.output())
            .await
            .map_err(|_| context)?
            .map_err(|err| format!("gh exec: {err}"))?,
        None => command
            .output()
            .await
            .map_err(|err| format!("gh command failed to execute: {err}"))?,
    };
    Ok(output)
}

impl GitHubAdapter for GhCliAdapter {
    fn run_async<'a>(
        &'a self,
        args: Vec<String>,
        timeout: Duration,
        timeout_context: String,
    ) -> GitHubFuture<'a, Result<String, String>> {
        Box::pin(async move { run_gh(&args, Some((timeout, timeout_context))).await })
    }
}

pub fn run_async(
    args: Vec<String>,
    timeout: Duration,
    timeout_context: String,
) -> GitHubFuture<'static, Result<String, String>> {
    GH.run_async(args, timeout, timeout_context)
}

pub async fn issue_state(repo: &str, issue_number: i64) -> Result<String, String> {
    let issue_number = issue_number.to_string();
    run_gh(
        &[
            "issue",
            "view",
            &issue_number,
            "--repo",
            repo,
            "--json",
            "state",
            "--jq",
            ".state",
        ],
        None,
    )
    .await
    .map(|value| value.trim().to_string())
}

pub(crate) async fn create_issue(
    repo: &str,
    issue: &issue_format::PreparedIssue,
) -> Result<CreatedIssue, String> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err("repo is required".to_string());
    }
    let body_file_path = write_issue_body_temp_file(issue.body())?;
    let body_file_arg = body_file_path.to_string_lossy().to_string();
    let mut args = vec![
        "issue".to_string(),
        "create".to_string(),
        "--repo".to_string(),
        repo.to_string(),
        "--title".to_string(),
        issue.title().to_string(),
        "--body-file".to_string(),
        body_file_arg,
    ];
    for label in issue.labels() {
        args.push("--label".to_string());
        args.push(label.to_string());
    }

    let url = GH
        .run_async(
            args,
            Duration::from_secs(10),
            format!("gh issue create timed out after 10s: {repo}"),
        )
        .await;
    let _ = std::fs::remove_file(&body_file_path);
    let url = url?.trim().to_string();
    let number = parse_issue_number_from_url(&url)
        .ok_or_else(|| format!("gh issue create returned unparseable url: {url}"))?;

    Ok(CreatedIssue { number, url })
}

fn write_issue_body_temp_file(body: &str) -> Result<PathBuf, String> {
    for attempt in 0..8 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "agentdesk-gh-issue-body-{}-{now}-{attempt}.md",
            std::process::id()
        ));

        match File::options().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(body.as_bytes())
                    .map_err(|err| format!("gh body temp write: {err}"))?;
                file.flush()
                    .map_err(|err| format!("gh body temp flush: {err}"))?;
                return Ok(path);
            }
            Err(_) => continue,
        }
    }

    Err("gh body temp file: unable to allocate unique path".to_string())
}

pub async fn gh_available() -> bool {
    let Ok(mut command) = gh_process().await else {
        return false;
    };
    command
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedIssue {
    pub number: i64,
    pub url: String,
}

fn parse_issue_number_from_url(url: &str) -> Option<i64> {
    static ISSUE_URL_RE: OnceLock<Regex> = OnceLock::new();
    ISSUE_URL_RE
        .get_or_init(|| Regex::new(r"/issues/(\d+)\s*$").expect("valid issue url regex"))
        .captures(url)
        .and_then(|caps| caps.get(1))
        .and_then(|value| value.as_str().parse::<i64>().ok())
}

pub async fn list_repos_pg(pool: &PgPool) -> Result<Vec<RepoRow>, String> {
    let rows = sqlx::query(
        "SELECT id, display_name, sync_enabled, last_synced_at::text AS last_synced_at
         FROM github_repos
         ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list github_repos pg: {error}"))?;

    Ok(rows
        .into_iter()
        .map(|row| RepoRow {
            id: row.try_get::<String, _>("id").unwrap_or_default(),
            display_name: row.try_get("display_name").unwrap_or_default(),
            sync_enabled: row
                .try_get::<Option<bool>, _>("sync_enabled")
                .ok()
                .flatten()
                .unwrap_or(true),
            last_synced_at: row.try_get("last_synced_at").unwrap_or_default(),
        })
        .collect())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RepoRow {
    pub id: String,
    pub display_name: Option<String>,
    pub sync_enabled: bool,
    pub last_synced_at: Option<String>,
}

#[cfg(all(test, unix))]
mod gh_command_tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn slow_gh_leaves_the_runtime_free() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let script = r#"#!/bin/sh
: > "$0.$1.started"
sleep 0.3
: > "$0.$1.done"
case "$1" in
    --version) printf '\377' ;;
    issue) printf '[]' ;;
    *) exit 1 ;;
esac
"#;
        std::fs::write(&gh, script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _gh = crate::config::TestEnvVarGuard::set_path(GH_PATH_OVERRIDE_ENV, &gh);
        let lookup = async {
            assert!(gh_available().await);
            sync::fetch_issues("example/repo", None).await.unwrap()
        };
        tokio::pin!(lookup);
        for command in ["--version", "issue"] {
            let started = dir.path().join(format!("gh.{command}.started"));
            let done = dir.path().join(format!("gh.{command}.done"));
            while !started.exists() {
                tokio::select! {
                    _ = &mut lookup => panic!("missed gh {command}"),
                    _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                }
            }
            assert!(!done.exists(), "worker blocked during gh {command}");
        }
        assert!(lookup.await.issues.is_empty());
    }

    #[test]
    fn gh_missing_then_installed_is_resolved_again() {
        assert!(gh_path_with(None, || None).is_none());
        assert_eq!(
            gh_path_with(None, || Some("/fixture/gh".into())).as_deref(),
            Some("/fixture/gh")
        );
    }

    #[test]
    fn relative_gh_override_spawns_by_absolute_path() {
        let _gh = crate::config::TestEnvVarGuard::set_path(
            GH_PATH_OVERRIDE_ENV,
            std::path::Path::new("./adk-gh-probe/gh"),
        );
        let command = gh_command().expect("gh command");
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(
            command.get_program(),
            cwd.join("adk-gh-probe/gh").as_os_str()
        );
    }
}
