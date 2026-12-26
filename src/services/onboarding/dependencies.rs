use std::time::Duration;

use crate::services::platform::binary_resolver::{
    self as binaries, resolve_binary_with_login_shell, runtime_command,
};
use crate::services::session_host::registry::EngineInstall::{self, Open, Run};
use crate::services::session_host::registry::install_selected;
use ProgramState::*;
use serde::Serialize;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramState {
    Ready,
    Missing,
    LoginRequired,
    Unavailable,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Serialize)]
pub struct OnboardingProgram {
    pub id: &'static str,
    pub name: &'static str,
    pub note: &'static str,
    pub state: ProgramState,
    pub install: EngineInstall,
    pub manual: &'static str,
    pub required: bool,
}

#[derive(Clone, Copy)]
pub(super) enum CatalogRow {
    Program(OnboardingProgram),
    Engines(&'static str),
    Other(&'static str),
}
use CatalogRow::{Engines, Other, Program};

const fn entry(
    id: &'static str,
    name: &'static str,
    note: &'static str,
    install: EngineInstall,
    manual: &'static str,
    required: bool,
) -> CatalogRow {
    Program(OnboardingProgram {
        id,
        name,
        note,
        install,
        manual,
        required,
        state: ProgramState::Missing,
    })
}

const PROGRAMS: &[CatalogRow] = &[
    entry(
        "postgres",
        "PostgreSQL",
        "AgentDesk 영구 데이터 저장",
        Open("https://www.postgresql.org/download/"),
        "접속 가능한 PostgreSQL을 설정하고 서버 연결을 확인하세요.",
        true,
    ),
    entry(
        "claude",
        "Claude Code",
        "에이전트 CLI",
        Run("npm install -g @anthropic-ai/claude-code@latest"),
        "claude auth login",
        true,
    ),
    entry(
        "codex",
        "Codex CLI",
        "에이전트 CLI",
        Run("npm install -g @openai/codex"),
        "codex login",
        true,
    ),
    entry(
        "agy",
        "Antigravity CLI",
        "에이전트 CLI",
        if cfg!(unix) {
            Run("curl -fsSL https://antigravity.google/cli/install.sh | bash")
        } else {
            Open("https://antigravity.google/docs/install/")
        },
        "agy login",
        true,
    ),
    entry(
        "gh",
        "GitHub CLI",
        "GitHub 이슈 등록과 동기화",
        Open("https://github.com/cli/cli#installation"),
        "최신 gh를 설치하고 로그인 필요 시 gh auth login을 실행하세요.",
        false,
    ),
    entry(
        "cua-driver",
        "Cua Driver",
        "허용한 화면 넘겨받기와 데스크톱 앱 조작",
        Open("https://cua.ai/docs/cua-driver/quickstart"),
        "화면을 에이전트가 다룹니다. macOS 손쉬운 사용·화면 기록 권한은 직접 허용하고, 에이전트 연결은 별도로 확인하세요.",
        false,
    ),
    entry(
        "ego-browser",
        "ego lite",
        "허용한 로그인된 웹사이트에서 에이전트가 작업",
        Open(if cfg!(windows) {
            "https://lite.ego.app/document/en/docs/windows/quick-start"
        } else {
            "https://www.egolite.ai/document/en/docs/quick-start"
        }),
        "앱을 설치한 뒤 직접 실행하고 온보딩을 마치세요. 사이트 로그인 및 접근 허용은 직접 결정하세요.",
        false,
    ),
    entry(
        "tailscale",
        "Tailscale",
        "허용된 다른 기기에서 대시보드 보기",
        Open("https://tailscale.com/download"),
        "설치 후 직접 로그인하고 운영체제의 네트워크 권한을 확인하세요.",
        false,
    ),
    Engines("hc rex"),
    Other(
        "agentdesk agent-op herdr tmux cswap SidecarLauncher git sh bash curl npm brew pwsh powershell.exe cmd.exe ssh ssh.exe cp cat ps python3 security PlistBuddy lsof where.exe cargo hostname id kill launchctl mkfifo nssm pgrep procdump sc systemctl taskkill tasklist networksetup sample gcore plutil osascript sleep pg_config",
    ),
];

pub(super) fn catalog_entry(id: &str) -> Option<&'static CatalogRow> {
    let id = if id == "antigravity" { "agy" } else { id };
    PROGRAMS.iter().find(|row| match row {
        Program(row) => row.id == id,
        Engines(names) | Other(names) => names.split_ascii_whitespace().any(|name| name == id),
    })
}

pub fn program(id: &str) -> Option<OnboardingProgram> {
    match catalog_entry(id)? {
        Program(row) => Some(*row),
        _ => None,
    }
}

pub fn postgres_guidance() -> String {
    let row = postgres_program(false);
    format!(
        "{}: {} ({})",
        row.name,
        row.manual,
        install_hint(row.install)
    )
}

fn supported(id: &str) -> bool {
    match id {
        "ego-browser" => cfg!(any(target_os = "macos", windows)),
        "cua-driver" => binaries::desktop_driver_supported(),
        _ => cfg!(any(target_os = "macos", target_os = "linux", windows)),
    }
}

pub fn postgres_program(ready: bool) -> OnboardingProgram {
    let mut row = program("postgres").expect("postgres is required");
    row.state = if ready { Ready } else { Unavailable };
    row
}

pub async fn postgres_ready(pool: Option<&sqlx::PgPool>) -> bool {
    let Some(pool) = pool else { return false };
    tokio::time::timeout(
        Duration::from_secs(3),
        sqlx::query("SELECT 1").execute(pool),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

async fn status_command(mut command: std::process::Command, args: &[&str]) -> Option<Vec<u8>> {
    crate::config::test_instance::environment::configure_child_command(&mut command).ok()?;
    let mut command = tokio::process::Command::from(command);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    let output = tokio::time::timeout(Duration::from_secs(4), command.output())
        .await
        .ok()?
        .ok()?;
    output.status.success().then_some(output.stdout)
}

pub(super) async fn optional_state(id: &str) -> ProgramState {
    if id == "gh" {
        let Ok(command) = crate::github::gh_command() else {
            return Missing;
        };
        let args = [
            "auth",
            "status",
            "--hostname",
            "github.com",
            "--active",
            "--no-refresh",
            "--json=hosts",
        ];
        let Some(reply) = status_command(command, &args)
            .await
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        else {
            return Unavailable;
        };
        let hosts = &reply["hosts"];
        let account = &hosts["github.com"][0];
        let error = account["error"].as_str().unwrap_or_default();
        return match account["state"].as_str() {
            Some("success") => Ready,
            Some("refresh_expired") => LoginRequired,
            Some("error") if error.contains("HTTP 401") => LoginRequired,
            None if hosts.is_object() && account.is_null() => LoginRequired,
            _ => Unavailable,
        };
    }
    if id == "tailscale" {
        let Some(status) = binaries::tailscale_status().await else {
            return if binaries::tailscale_installed() {
                Unavailable
            } else {
                Missing
            };
        };
        return match status["BackendState"].as_str() {
            Some("Running") => Ready,
            Some("NeedsLogin" | "NeedsMachineAuth") => LoginRequired,
            _ => Unavailable,
        };
    }
    let command = if id == "cua-driver" {
        binaries::desktop_driver_path()
            .filter(|path| path.is_file())
            .map(|path| std::process::Command::new(path))
    } else {
        runtime_command(id).ok()
    };
    let Some(command) = command else {
        return Missing;
    };
    let arg = if id == "ego-browser" {
        "skill"
    } else {
        "--version"
    };
    if status_command(command, &[arg]).await.is_some() {
        Ready
    } else {
        Unavailable
    }
}

fn optional_programs() -> impl Iterator<Item = OnboardingProgram> {
    PROGRAMS.iter().filter_map(|entry| {
        let Program(mut row) = *entry else {
            return None;
        };
        if row.required || !supported(row.id) {
            return None;
        }
        if row.id == "gh"
            && cfg!(target_os = "macos")
            && resolve_binary_with_login_shell("brew").is_some()
        {
            row.install = Run("brew install gh");
        }
        Some(row)
    })
}

pub async fn optional_statuses() -> Vec<OnboardingProgram> {
    futures::future::join_all(optional_programs().map(|mut row| async move {
        row.state = optional_state(row.id).await;
        row
    }))
    .await
}

pub async fn programs(pg_ready: bool) -> Vec<OnboardingProgram> {
    let mut result = vec![postgres_program(pg_ready)];
    result.extend(optional_statuses().await);
    result
}

pub fn install_hint(install: EngineInstall) -> &'static str {
    match install {
        Run(command) | Open(command) => command,
    }
}

pub(super) fn install(id: &str) -> Option<Result<(), String>> {
    let row = optional_programs().find(|row| row.id == id)?;
    if matches!(row.install, Run(_)) && row.id == "gh" && crate::github::gh_command().is_ok() {
        return Some(Ok(()));
    }
    Some(install_selected(row.install))
}
