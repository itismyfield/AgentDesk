use std::time::Duration;

use crate::domain::host_observation::hosted_kinds;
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
    Engines,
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

const WINDOWS_GUIDE: EngineInstall = Open(
    "https://github.com/itismyfield/AgentDesk/blob/main/docs/onboarding.md#windows-acp-and-runner-join",
);

const PROGRAMS: &[CatalogRow] = &[
    entry(
        "postgres",
        "PostgreSQL",
        "AgentDesk 영구 데이터 저장",
        Open("https://www.postgresql.org/download/"),
        "PostgreSQL을 설정하고 서버 연결을 확인해 주세요.",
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
        "node",
        "Node.js",
        "AI 연결 프로그램(ACP) 실행",
        Open("https://nodejs.org/en/download"),
        "22 이상을 설치하고 다시 확인해 주세요.",
        true,
    ),
    entry(
        "claude-acp",
        "Claude ACP",
        "버전이 정해진 AI 연결 프로그램",
        WINDOWS_GUIDE,
        "이번 버전의 잠금 파일에 지정된 패키지를 설치해 주세요.",
        true,
    ),
    entry(
        "codex-acp",
        "Codex ACP",
        "버전이 정해진 AI 연결 프로그램",
        WINDOWS_GUIDE,
        "이번 버전의 잠금 파일에 지정된 패키지를 설치해 주세요.",
        true,
    ),
    entry(
        "acp-initialize",
        "AI 연결 프로그램(ACP) 초기화",
        "두 프로그램의 초기화 응답",
        WINDOWS_GUIDE,
        "설치와 초기화 검사를 마치고 다시 확인해 주세요.",
        true,
    ),
    entry(
        "gh",
        "GitHub CLI",
        "GitHub 이슈 등록과 동기화",
        Open("https://github.com/cli/cli#installation"),
        "gh를 설치하고 로그인이 필요하면 gh auth login을 실행해 주세요.",
        false,
    ),
    entry(
        "cua-driver",
        "Cua Driver",
        "허용한 화면 넘겨받기와 데스크톱 앱 조작",
        Open("https://cua.ai/docs/cua-driver/quickstart"),
        "에이전트가 화면을 다뤄요. macOS에서 손쉬운 사용과 화면 기록을 직접 허용하고 에이전트 연결도 따로 확인해 주세요.",
        false,
    ),
    entry(
        "ego-browser",
        "ego lite",
        "로그인한 사이트 중 허용한 곳에서만 에이전트가 작업",
        Open(if cfg!(windows) {
            "https://lite.ego.app/document/en/docs/windows/quick-start"
        } else {
            "https://www.egolite.ai/document/en/docs/quick-start"
        }),
        "앱을 설치하고 직접 열어 처음 설정을 마쳐 주세요. 사이트 로그인과 접근 허용은 직접 결정해요.",
        false,
    ),
    entry(
        "tailscale",
        "Tailscale",
        "허용된 다른 기기에서 대시보드 보기",
        Open("https://tailscale.com/download"),
        "설치 후 직접 로그인하고 운영체제의 네트워크 권한을 확인해 주세요.",
        false,
    ),
    Engines,
    Other(
        "agentdesk agent-op hosted tmux cswap SidecarLauncher git sh bash curl npm brew pwsh powershell.exe cmd.exe ssh ssh.exe cp cat ps python3 security PlistBuddy lsof where.exe cargo hostname id kill launchctl open rundll32 xdg-open mkfifo nssm pgrep procdump sc systemctl taskkill tasklist networksetup sample gcore plutil osascript sleep pg_config",
    ),
];

pub(super) fn catalog_entry(id: &str) -> Option<&'static CatalogRow> {
    let id = if id == "antigravity" { "agy" } else { id };
    PROGRAMS.iter().find(|row| match row {
        Program(row) => row.id == id,
        Engines => hosted_kinds().any(|host| host.label() == id),
        Other(names) => names.split_ascii_whitespace().any(|name| name == id),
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
    let url = install_hint(row.install);
    format!("{}: {} ({url})", row.name, row.manual)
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

async fn command_state(id: &str, mut command: std::process::Command) -> ProgramState {
    if crate::config::test_instance::environment::configure_child_command(&mut command).is_err() {
        return Unavailable;
    }
    let args: &[&str] = match id {
        "gh" => &["api", "--hostname", "github.com", "user", "--silent"],
        "ego-browser" => &["skill"],
        _ => &["--version"],
    };
    let mut command = tokio::process::Command::from(command);
    command
        .args(args)
        .kill_on_drop(id != "gh")
        .stdin(std::process::Stdio::null());
    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(4), command.output()).await
    else {
        return Unavailable;
    };
    if output.status.success() {
        Ready
    } else if id == "gh"
        && (output.status.code() == Some(4)
            || String::from_utf8_lossy(&output.stderr).contains("HTTP 401"))
    {
        LoginRequired
    } else {
        Unavailable
    }
}

pub(super) async fn optional_state(id: &str) -> ProgramState {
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
    let command = match id {
        "gh" => crate::github::gh_command().ok(),
        "cua-driver" => binaries::desktop_driver_path()
            .filter(|path| path.is_file())
            .map(|path| std::process::Command::new(path)),
        _ => runtime_command(id).ok(),
    };
    match command {
        Some(command) => command_state(id, command).await,
        None => Missing,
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

#[cfg(windows)]
async fn windows_probe(
    mut command: std::process::Command,
    seconds: u64,
) -> Option<std::process::Output> {
    command
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .stdin(std::process::Stdio::null());
    crate::config::test_instance::environment::configure_child_command(&mut command).ok()?;
    let mut child = tokio::process::Command::from(command);
    tokio::time::timeout(
        Duration::from_secs(seconds),
        child.kill_on_drop(true).output(),
    )
    .await
    .ok()?
    .ok()
}

#[cfg(windows)]
pub async fn windows_programs() -> Vec<OnboardingProgram> {
    use crate::services::agy_acp::{self, dialect::Dialect};
    let row = |id: &str, state| OnboardingProgram {
        state,
        ..program(id).expect("required program")
    };
    let node = agy_acp::windows_node();
    let ready = if let Some(path) = &node {
        let mut command = std::process::Command::new(path);
        command.arg("--version");
        if windows_probe(command, 4).await.is_some_and(|output| {
            output.status.success()
                && agy_acp::support::parse_version(std::str::from_utf8(&output.stdout).ok())
                    .is_some_and(|version| version[0] >= 22)
        }) {
            Ready
        } else {
            Unavailable
        }
    } else {
        Missing
    };
    let mut rows = vec![row("node", ready)];
    let root = crate::config::runtime_root();
    for (id, dialect) in [
        ("claude-acp", Dialect::Claude),
        ("codex-acp", Dialect::Codex),
    ] {
        let state = match root
            .as_ref()
            .map(|root| agy_acp::windows_adapter_entry(root, dialect))
        {
            Some(Ok(_)) => Ready,
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => Unavailable,
            Some(Err(_)) => Missing,
            None => Unavailable,
        };
        rows.push(row(id, state));
    }
    let state = if let Some((node, root)) = node
        .zip(root)
        .filter(|_| rows.iter().all(|p| p.state == Ready))
    {
        let dir = root.join("acp-agents");
        let verify = dir.join("verify.mjs");
        if !verify.is_file() {
            Missing
        } else if !std::fs::read_to_string(&verify).ok().is_some_and(|script| {
            script
                .lines()
                .eq(include_str!("../../../sidecars/acp-agents/verify.mjs").lines())
        }) {
            Unavailable
        } else {
            let mut command = std::process::Command::new(node);
            command.arg(verify).arg(dir);
            if windows_probe(command, 40)
                .await
                .is_some_and(|output| output.status.success())
            {
                Ready
            } else {
                Unavailable
            }
        }
    } else {
        Unavailable
    };
    rows.push(row("acp-initialize", state));
    rows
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
