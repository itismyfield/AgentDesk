use crate::services::onboarding::{
    self,
    dependencies::{self, OnboardingProgram, ProgramState},
    init::{self, OnboardingAgentKind},
    secretary,
};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
#[cfg(target_os = "macos")]
use std::fmt::Write as FmtWrite;
use std::fs;
use std::io::{self, BufRead, Write as IoWrite};
use std::path::{Path, PathBuf};

use super::args::EmitLaunchdPlistArgs;
#[cfg(target_os = "macos")]
use super::{args::LaunchdPlistFlavorArg, dcserver};
use crate::services::provider::{ProviderKind, ProviderRuntimeExt};

#[derive(serde::Deserialize)]
struct DiscordUser {
    username: String,
    id: String,
}

#[derive(serde::Deserialize)]
struct DiscordGuild {
    id: String,
    name: String,
}

#[derive(serde::Deserialize)]
struct DiscordChannel {
    id: String,
    name: Option<String>,
    #[serde(rename = "type")]
    channel_type: u8,
}

async fn discord_get<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    token: &str,
    path: &str,
) -> Result<T, String> {
    let resp = onboarding::discord_get(client, token, path)
        .await
        .map_err(|e| format!("HTTP error: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("Discord API {} — {}", resp.status(), path));
    }
    resp.json().await.map_err(|e| format!("Parse error: {}", e))
}

fn prompt_line(msg: &str) -> String {
    print!("{}", msg);
    if let Err(e) = io::stdout().flush() {
        eprintln!("stdout flush failed: {e}");
        std::process::exit(1);
    }
    let mut buf = String::new();
    if let Err(e) = io::stdin().lock().read_line(&mut buf) {
        eprintln!("stdin read failed: {e}");
        std::process::exit(1);
    }
    buf.trim().to_string()
}

fn prompt_select(msg: &str, options: &[&str]) -> usize {
    println!("\n{}", msg);
    for (i, opt) in options.iter().enumerate() {
        println!("  [{}] {}", i + 1, opt);
    }
    loop {
        let input = prompt_line("선택: ");
        if let Ok(n) = input.parse::<usize>() {
            if n >= 1 && n <= options.len() {
                return n - 1;
            }
        }
        println!("1-{} 사이의 숫자를 입력하세요.", options.len());
    }
}

fn prompt_agent_kind(role: &str) -> Option<OnboardingAgentKind> {
    println!("  {role}: 에이전트 종류");
    println!("    [1] 일반 (기본)");
    println!(
        "    [2] 비서: 일반과 달리 요청을 먼저 확인하고, 넓게 조사하며, 결제·발송 전에는 물어봅니다."
    );
    loop {
        match prompt_line("    선택 (Enter: 기존 유지, 새 에이전트는 일반): ").as_str()
        {
            "" => return None,
            "1" => return Some(OnboardingAgentKind::General),
            "2" => return Some(OnboardingAgentKind::Secretary),
            _ => println!("1 또는 2를 입력하세요."),
        }
    }
}

fn prompt_secretary_answers(role: &str, provider: &str) -> Result<(), String> {
    let path = crate::services::agent_prompt::resolve_agent_prompt_path(role, Some(provider))
        .ok_or("cannot determine runtime root")?;
    let saved = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let Some((_, answers)) = secretary::read(&saved) else {
        println!("  {role}: 직접 고친 비서 응대 설정은 그대로 둡니다.");
        return Ok(());
    };
    println!("\n  {role}: 비서가 답하는 방식 (Enter: [ ] 안의 값 그대로, -: 비우기)");
    let questions = secretary::QUESTIONS.iter().zip(&answers);
    let changes = questions.map(|([_, label, example, ..], answer)| {
        let input = prompt_line(&format!("    {label} (예: {example}) [{answer}]: "));
        (!input.is_empty()).then(|| if input == "-" { String::new() } else { input })
    });
    secretary::save(&path, &saved, &changes.collect::<Vec<_>>())
}

fn prompt_yes_no(msg: &str, default: bool) -> bool {
    let suffix = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let input = prompt_line(&format!("{msg} {suffix}: "));
        let normalized = input.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return default;
        }
        match normalized.as_str() {
            "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => println!("y 또는 n으로 입력하세요."),
        }
    }
}

fn choose_engine() -> Result<Option<&'static str>, String> {
    use crate::services::session_host::registry::CoreEngineUsability::*;
    use onboarding::engine::{EngineStep, require_ready};
    loop {
        let found = onboarding::engine_status();
        if found.step == EngineStep::NotRequired {
            return require_ready(&found, None);
        }
        println!("\n터미널 엔진");
        for engine in &found.engines {
            let state = match &engine.usability {
                Usable => "쓸 수 있음".into(),
                Absent => "없음".into(),
                Unanswered(error) => format!("설치됐지만 답하지 않음\n    {error}"),
            };
            println!("  {}: {state}", engine.engine);
        }
        match (found.step, found.selected) {
            (EngineStep::Ask, Some(selected)) => {
                let picked = prompt_line_default("  기본 엔진", selected);
                match require_ready(&found, Some(&picked)) {
                    Ok(engine) => return Ok(engine),
                    Err(error) => println!("{error}"),
                }
                continue;
            }
            (_, Some(selected)) => {
                println!("  {selected} 하나만 쓸 수 있어 기본 엔진으로 정했어요.")
            }
            (EngineStep::Recheck, None) if prompt_yes_no("  다시 확인할까요?", true) => {
                continue;
            }
            (EngineStep::Install, None) => {
                let mut options: Vec<_> = found.engines.iter().map(|e| e.note).collect();
                options.push("종료");
                if let Some(engine) = found
                    .engines
                    .get(prompt_select("설치할 엔진을 고르세요:", &options))
                    && install_onboarding_program(engine.engine, engine.install)
                {
                    continue;
                }
            }
            _ => {}
        }
        return require_ready(&found, None);
    }
}

fn prompt_line_default(msg: &str, default: &str) -> String {
    let input = prompt_line(&format!("{msg} [{default}]: "));
    if input.trim().is_empty() {
        default.to_string()
    } else {
        input
    }
}

fn prompt_parsed<T: std::str::FromStr + ToString>(
    msg: &str,
    default: T,
    hint: &str,
    valid: impl Fn(&T) -> bool,
) -> T {
    let default = default.to_string();
    loop {
        match prompt_line_default(msg, &default).parse::<T>() {
            Ok(value) if valid(&value) => return value,
            _ => println!("{hint}"),
        }
    }
}

fn cli_init_provider_from_index(index: usize) -> &'static str {
    ProviderKind::provider_for_cli_init_index(index)
        .or_else(ProviderKind::default_channel_provider)
        .and_then(|provider| provider.registry_entry())
        .map_or("claude", |entry| entry.id)
}

fn offer_programs(
    mut programs: Vec<OnboardingProgram>,
    select: impl FnOnce(&str, &[&str]) -> usize,
) -> Option<OnboardingProgram> {
    programs.retain(|row| row.state != ProgramState::Ready);
    if programs.is_empty() {
        return None;
    }
    for row in &programs {
        println!("  {}: {} ({:?})", row.name, row.note, row.state);
        println!("    {}", row.manual);
    }
    let mut options: Vec<_> = programs.iter().map(|row| row.name).collect();
    options.push("모두 건너뛰기");
    programs
        .get(select("설치하거나 다시 확인할 프로그램:", &options))
        .copied()
}

fn postgres_setup_error(
    error: &crate::db::postgres::PgConnectFailure,
    password: Option<&str>,
) -> String {
    let message = crate::utils::redact::redact_known_secrets(&error.to_string());
    match password {
        Some(value) if !value.is_empty() => message.replace(value, "***"),
        _ => message,
    }
}

fn install_onboarding_program(
    id: &str,
    install: crate::services::session_host::registry::EngineInstall,
) -> bool {
    use crate::services::session_host::registry::EngineInstall::*;
    match install {
        Run(command) => {
            println!("  공식 설치 명령: {command}");
            if !prompt_yes_no("  이 명령을 실행할까요?", false) {
                return false;
            }
            if let Some(error) = onboarding::engine::install(id).error {
                println!("  설치하지 못했어요: {error}\n  직접 실행: {command}");
            }
        }
        Open(page) => {
            println!("  공식 받는 곳에서 설치해 주세요: {page}");
            prompt_line("  설치를 마치면 Enter를 눌러 다시 확인해요: ");
        }
    }
    true
}

fn prompt_multi_select(msg: &str, options: &[(String, String)]) -> Vec<usize> {
    println!("\n{}", msg);
    for (i, (name, id)) in options.iter().enumerate() {
        println!("  [{}] {} ({})", i + 1, name, id);
    }
    println!("  (쉼표로 구분하여 여러 개 선택 가능, 예: 1,3,5)");
    loop {
        let input = prompt_line("선택: ");
        let selected: Vec<usize> = input
            .split(',')
            .filter_map(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n >= 1 && n <= options.len())
            .map(|n| n - 1)
            .collect();
        if !selected.is_empty() {
            return selected;
        }
        println!("최소 하나 이상 선택하세요.");
    }
}

#[cfg(unix)]
fn preferred_agentdesk_cli_dir(home: &Path) -> PathBuf {
    preferred_agentdesk_cli_dir_with_path(home, std::env::var_os("PATH").as_deref())
}

#[cfg(unix)]
fn preferred_agentdesk_cli_dir_with_path(home: &Path, path: Option<&OsStr>) -> PathBuf {
    let preferred_dirs = [home.join("bin"), home.join(".local").join("bin")];
    let Some(path) = path else {
        return preferred_dirs[0].clone();
    };
    for entry in std::env::split_paths(path) {
        if preferred_dirs.iter().any(|candidate| candidate == &entry) {
            return entry;
        }
    }
    preferred_dirs[0].clone()
}

#[cfg(unix)]
fn agentdesk_cli_wrapper_script(home: &Path) -> String {
    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail

home_dir="${{HOME:-{home_dir}}}"
candidates=(
  "$home_dir/.adk/release/bin/agentdesk"
  "$home_dir/.adk/release/agentdesk"
)

for candidate in "${{candidates[@]}}"; do
  if [ -x "$candidate" ]; then
    exec "$candidate" "$@"
  fi
done

echo "agentdesk: no installed runtime binary found" >&2
echo "looked for:" >&2
for candidate in "${{candidates[@]}}"; do
  echo "  - $candidate" >&2
done
exit 127
"#,
        home_dir = home.display()
    )
}

#[cfg(unix)]
fn ensure_global_agentdesk_cli(home: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;

    let wrapper_dir = preferred_agentdesk_cli_dir(home);
    fs::create_dir_all(&wrapper_dir).map_err(|e| {
        format!(
            "Failed to create CLI directory {}: {e}",
            wrapper_dir.display()
        )
    })?;
    let wrapper_path = wrapper_dir.join("agentdesk");
    fs::write(&wrapper_path, agentdesk_cli_wrapper_script(home)).map_err(|e| {
        format!(
            "Failed to write CLI wrapper {}: {e}",
            wrapper_path.display()
        )
    })?;
    let mut permissions = fs::metadata(&wrapper_path)
        .map_err(|e| format!("Failed to stat CLI wrapper {}: {e}", wrapper_path.display()))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&wrapper_path, permissions).map_err(|e| {
        format!(
            "Failed to make CLI wrapper executable {}: {e}",
            wrapper_path.display()
        )
    })?;
    Ok(wrapper_path)
}

fn default_shared_prompt() -> &'static str {
    r#"<!-- profile: all -->
## Communication
- Respond in the user's language.
- Discord 발신자는 `[User: NAME (ID: N)]` prefix로 구분한다.

## Work Style
- Plan briefly, verify before reporting done, fix bugs autonomously.
- Check `GET /api/docs` or `GET /api/docs/{group}/{category}` before guessing ADK API calls.
- ADK API 반복 시행착오는 `api-friction`으로 기록 (DB 직접 접근 우회 금지).
<!-- /profile -->

<!-- profile: full -->
## Search Safety
- `grep -r` 직접 사용 대신 `rg` 또는 Grep tool (.gitignore 존중).
- 검색 범위는 필요한 하위 디렉터리로 한정.
- 부득이 시 `--exclude-dir={target,node_modules,.git,dist,build,.next}` 필수.
<!-- /profile -->

<!-- profile: review-lite -->
## Review 모드
- 한국어로 소통. 코드/문서 검증 후 평가. raw 로그 덤프 금지.
<!-- /profile -->
"#
}

fn default_agent_prompt(role_id: &str) -> String {
    format!(
        r#"# {}

## identity
- role: {}
- mission: Assist with tasks in this channel

## working_rules
- Follow the shared agent rules
- Ask clarifying questions only when requirements are genuinely ambiguous
"#,
        role_id, role_id
    )
}

#[cfg(target_os = "macos")]
fn launchd_path_env(home: &Path) -> String {
    let home_str = home.display();
    format!(
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:{home_str}/.cargo/bin:{home_str}/.local/bin:{home_str}/bin"
    )
}

#[cfg(target_os = "macos")]
fn launchd_label(flavor: LaunchdPlistFlavorArg) -> &'static str {
    match flavor {
        LaunchdPlistFlavorArg::Release => dcserver::AGENTDESK_DCSERVER_LAUNCHD_LABEL,
    }
}

#[cfg(target_os = "macos")]
fn default_launchd_root_dir(home: &Path, flavor: LaunchdPlistFlavorArg) -> PathBuf {
    match flavor {
        LaunchdPlistFlavorArg::Release => {
            crate::config::runtime_root().unwrap_or_else(|| home.join(".adk").join("release"))
        }
    }
}

#[cfg(target_os = "macos")]
const LAUNCHD_NOFILE_SOFT_LIMIT_TARGET: u64 = 16_384;

#[cfg(target_os = "macos")]
fn clamp_launchd_nofile_soft_limit(hard_limit: u64) -> Option<u64> {
    if hard_limit == 0 {
        return None;
    }

    if hard_limit == libc::RLIM_INFINITY as u64 {
        return Some(LAUNCHD_NOFILE_SOFT_LIMIT_TARGET);
    }

    Some(LAUNCHD_NOFILE_SOFT_LIMIT_TARGET.min(hard_limit))
}

#[cfg(target_os = "macos")]
fn launchd_nofile_soft_limit() -> Option<u64> {
    let mut limits = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    let result = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limits.as_mut_ptr()) };
    if result != 0 {
        return None;
    }

    let limits = unsafe { limits.assume_init() };
    clamp_launchd_nofile_soft_limit(limits.rlim_max as u64)
}

#[cfg(target_os = "macos")]
fn render_launchd_nofile_resource_limit_xml() -> String {
    let Some(nofile_soft) = launchd_nofile_soft_limit() else {
        return String::new();
    };

    format!(
        r#"  <key>SoftResourceLimits</key>
  <dict>
    <key>NumberOfFiles</key>
    <integer>{nofile_soft}</integer>
  </dict>
"#
    )
}

#[cfg(target_os = "macos")]
fn generate_launchd_plist(home: &Path, agentdesk_bin: &Path) -> String {
    let root_dir = default_launchd_root_dir(home, LaunchdPlistFlavorArg::Release);
    generate_launchd_plist_for_flavor_with_root(
        LaunchdPlistFlavorArg::Release,
        home,
        agentdesk_bin,
        &root_dir,
        None,
    )
}

#[cfg(target_os = "macos")]
fn generate_launchd_plist_for_flavor_with_root(
    flavor: LaunchdPlistFlavorArg,
    home: &Path,
    agentdesk_bin: &Path,
    root_dir: &Path,
    label_override: Option<&str>,
) -> String {
    let home_str = home.display();
    let bin_str = agentdesk_bin.display();
    let label = label_override
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| launchd_label(flavor));
    let label_xml = xml_escape(label);
    let root_str = root_dir.display();
    let logs_dir = root_dir.join("logs");
    let logs_str = logs_dir.display();
    let path_env = launchd_path_env(home);
    let extra_env_xml = render_launchd_env_entries_xml(
        &root_dir.join("config").join("launchd.env"),
        &[dcserver::AGENTDESK_DCSERVER_LABEL_ENV],
    );
    let nofile_resource_limit_xml = render_launchd_nofile_resource_limit_xml();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label_xml}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin_str}</string>
    <string>dcserver</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>ProcessType</key><string>Interactive</string>
{nofile_resource_limit_xml}  <key>WorkingDirectory</key>
  <string>{root_str}</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>PATH</key>
    <string>{path_env}</string>
    <key>HOME</key>
    <string>{home_str}</string>
    <key>AGENTDESK_ROOT_DIR</key>
    <string>{root_str}</string>
    <key>AGENTDESK_DCSERVER_LABEL</key>
    <string>{label_xml}</string>
{extra_env_xml}
  </dict>
  <key>StandardOutPath</key>
  <string>{logs_str}/dcserver.launchd.stdout.log</string>
  <key>StandardErrorPath</key>
  <string>{logs_str}/dcserver.launchd.stderr.log</string>
</dict>
</plist>"#,
    )
}

#[cfg(target_os = "macos")]
fn render_launchd_env_entries_xml(env_file: &Path, excluded_keys: &[&str]) -> String {
    let mut xml = String::new();
    for (key, value) in read_launchd_env_entries(env_file) {
        if excluded_keys.iter().any(|excluded| key == *excluded) {
            continue;
        }
        let _ = writeln!(xml, "    <key>{}</key>", xml_escape(&key));
        let _ = writeln!(xml, "    <string>{}</string>", xml_escape(&value));
    }
    xml
}

#[cfg(target_os = "macos")]
fn read_launchd_env_entries(env_file: &Path) -> Vec<(String, String)> {
    let Ok(contents) = fs::read_to_string(env_file) else {
        return Vec::new();
    };

    contents
        .lines()
        .filter_map(parse_launchd_env_line)
        .collect()
}

#[cfg(target_os = "macos")]
fn parse_launchd_env_line(line: &str) -> Option<(String, String)> {
    let mut line = line.trim().trim_end_matches('\r');
    if line.is_empty() || line.starts_with('#') {
        return None;
    }

    if let Some(rest) = line.strip_prefix("export ") {
        line = rest.trim();
    }

    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    if key.is_empty()
        || !key.chars().enumerate().all(|(idx, ch)| {
            ch == '_' || ch.is_ascii_alphanumeric() && (idx > 0 || !ch.is_ascii_digit())
        })
    {
        return None;
    }

    let mut value = value.trim().to_string();
    if value.len() >= 2 {
        let quoted_with_double = value.starts_with('"') && value.ends_with('"');
        let quoted_with_single = value.starts_with('\'') && value.ends_with('\'');
        if quoted_with_double || quoted_with_single {
            value = value[1..value.len() - 1].to_string();
        }
    }

    Some((key.to_string(), value))
}

#[cfg(target_os = "macos")]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn prompt_postgres_config(
    existing: &crate::config::DatabaseConfig,
) -> crate::config::DatabaseConfig {
    let mut database = existing.clone();
    database.enabled = true;
    database.host = prompt_line_default("  PostgreSQL host", &database.host);
    database.port = prompt_parsed(
        "  PostgreSQL port",
        database.port,
        "유효한 포트 번호를 입력하세요.",
        |_| true,
    );
    database.dbname = prompt_line_default("  PostgreSQL database name", &database.dbname);
    database.user = prompt_line_default("  PostgreSQL user", &database.user);

    let password = prompt_line("  PostgreSQL password (Enter로 기존 값 유지): ");
    if !password.is_empty() {
        database.password = Some(password);
    }
    database
        .password
        .get_or_insert_with(|| "agentdesk".to_owned());
    database.pool_max = prompt_parsed(
        "  PostgreSQL pool_max",
        database.pool_max.max(1),
        "1 이상의 숫자를 입력하세요.",
        |value| *value > 0,
    );
    database
}

pub fn handle_init(reconfigure: bool) {
    let root = crate::config::runtime_root().unwrap_or_else(|| {
        eprintln!("Error: cannot determine runtime directory");
        std::process::exit(1);
    });

    if !reconfigure && init::has_existing_configuration(&root) {
        println!("기존 설정이 발견되었습니다: {}", root.display());
        println!("재설정하려면 reconfigure를 사용하세요.");
        return;
    }

    println!("═══════════════════════════════════════");
    println!("  AgentDesk 초기 설정 (v{})", super::VERSION);
    println!("═══════════════════════════════════════\n");

    if reconfigure {
        println!("[재설정 모드] 기존 설정을 보존하며 변경합니다.\n");
    }

    if let Err(error) = run_init(&root, reconfigure) {
        eprintln!("{error}");
    }
}

fn run_init(root: &Path, reconfigure: bool) -> Result<(), String> {
    let existing_database = init::database_defaults(root);

    println!("Step 1/6: Discord 봇 토큰");
    println!("  Discord Developer Portal에서 봇을 생성하세요:");
    println!("  https://discord.com/developers/applications\n");
    let token = prompt_line("봇 토큰 입력: ");
    if token.is_empty() {
        return Err("토큰이 비어있습니다. 종료합니다.".into());
    }

    println!("\n봇 정보를 확인 중...");
    let rt = tokio::runtime::Runtime::new()
        .map_err(|e| format!("Failed to create async runtime: {e}"))?;
    let client = reqwest::Client::new();
    let bot_user: DiscordUser = rt
        .block_on(discord_get(&client, &token, "/users/@me"))
        .map_err(|e| format!("토큰 검증 실패: {e}\n올바른 봇 토큰을 입력했는지 확인하세요."))?;
    println!("  봇 이름: {} (ID: {})", bot_user.username, bot_user.id);

    println!("\nStep 2/6: 서버 및 채널 스캔");
    let guilds: Vec<DiscordGuild> = rt
        .block_on(discord_get(&client, &token, "/users/@me/guilds"))
        .map_err(|e| format!("서버 목록 조회 실패: {e}"))?;
    let guild = match guilds.as_slice() {
        [] => {
            return Err("봇이 참여한 서버가 없습니다.\n먼저 봇을 서버에 초대하세요.".into());
        }
        [guild] => {
            println!("  서버: {}", guild.name);
            guild
        }
        guilds => {
            let names: Vec<&str> = guilds.iter().map(|g| g.name.as_str()).collect();
            &guilds[prompt_select("사용할 서버를 선택하세요:", &names)]
        }
    };
    let channels: Vec<DiscordChannel> = rt
        .block_on(discord_get(
            &client,
            &token,
            &format!("/guilds/{}/channels", guild.id),
        ))
        .map_err(|e| format!("채널 목록 조회 실패: {e}"))?;
    let text_channels: Vec<(String, String)> = channels
        .into_iter()
        .filter(|c| c.channel_type == 0)
        .map(|c| (c.name.unwrap_or_else(|| c.id.clone()), c.id))
        .collect();
    if text_channels.is_empty() {
        return Err("텍스트 채널을 찾을 수 없습니다.".into());
    }
    let selected = prompt_multi_select("에이전트를 배정할 채널을 선택하세요:", &text_channels);

    println!("\nStep 3/6: 템플릿 선택");
    let solo = prompt_select(
        "조직 템플릿을 선택하세요:",
        &[
            "solo — 단일 에이전트 (모든 채널 동일)",
            "small-team — 채널별 역할 분리",
        ],
    ) == 0;
    if !solo {
        println!("\n각 채널에 역할 ID를 지정하세요 (예: td, pd, designer):");
    }
    let mut seen = HashSet::new();
    let channel_mappings: Vec<_> = selected
        .iter()
        .copied()
        .filter(|idx| seen.insert(*idx))
        .map(|idx| {
            let (name, id) = &text_channels[idx];
            let role = if solo {
                "assistant".to_string()
            } else {
                match prompt_line(&format!("  #{name} → 역할: ")) {
                    role if role.is_empty() => name.clone(),
                    role => role,
                }
            };
            init::InitChannel {
                id: id.clone(),
                name: name.clone(),
                role,
            }
        })
        .collect();
    let role_kinds: BTreeMap<_, _> = channel_mappings
        .iter()
        .map(|mapping| &mapping.role)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|role| (role.clone(), prompt_agent_kind(role)))
        .collect();

    let provider = loop {
        let provider = cli_init_provider_from_index(prompt_select(
            "AI 프로바이더를 선택하세요:",
            &ProviderKind::cli_init_labels(),
        ));
        match rt.block_on(onboarding::require_provider(provider)) {
            Ok(()) => break provider,
            Err(error) => println!("  {error}"),
        }
        if !prompt_yes_no("설치·로그인을 마친 뒤 다시 확인할까요?", false) {
            return Err("로그인된 provider CLI가 필요합니다.".into());
        }
    };
    let engine = choose_engine()?;

    println!("\nStep 4/6: 소유자 설정");
    let owner =
        prompt_line("Discord 사용자 ID (Enter로 건너뛰기 — 첫 메시지 발신자가 자동 등록): ");
    println!("\nStep 5/6: PostgreSQL 설정");
    let database = loop {
        let mut config = crate::config::Config::default();
        config.database = prompt_postgres_config(&existing_database);
        match rt.block_on(crate::db::postgres::connect_for_bootstrap(&config)) {
            Ok(Some(_)) => break config.database,
            Ok(None) => println!("  PostgreSQL이 비활성화되어 있습니다."),
            Err(error) => println!(
                "  {}",
                postgres_setup_error(&error, config.database.password.as_deref())
            ),
        }
        println!("  {}", dependencies::postgres_guidance());
        if !prompt_yes_no("  PostgreSQL을 준비한 뒤 다시 확인할까요?", false) {
            return Err("PostgreSQL 연결이 필요합니다.".into());
        }
    };
    while let Some(row) = offer_programs(
        rt.block_on(dependencies::optional_statuses()),
        prompt_select,
    ) {
        if row.state == ProgramState::Missing {
            install_onboarding_program(row.id, row.install);
        } else if !prompt_yes_no("  안내대로 직접 확인한 뒤 다시 확인할까요?", false)
        {
            break;
        }
    }

    println!("\nStep 6/6: 설정 파일 생성\n");
    let setup = init::PrimaryBot {
        guild_id: &guild.id,
        token: &token,
        provider,
        owner_id: (!owner.is_empty()).then_some(owner.as_str()),
        engine,
    };
    let (org_path, agentdesk_config_path, compose_path) = setup
        .write_artifacts(
            root,
            &channel_mappings,
            &role_kinds,
            if solo {
                "My Agent Org"
            } else {
                "Small Team Org"
            },
            &database,
            reconfigure,
        )
        .map_err(|e| format!("설정 파일 생성 실패: {e}"))?;
    for path in [&org_path, &agentdesk_config_path]
        .into_iter()
        .chain(&compose_path)
    {
        println!("  [OK] {}", path.display());
    }

    let agents_root = crate::runtime_layout::managed_agents_root(root);
    write_prompt_if_missing(
        &crate::runtime_layout::shared_prompt_path(root),
        default_shared_prompt(),
    )?;
    for mapping in &channel_mappings {
        let role = &mapping.role;
        write_prompt_if_missing(
            &agents_root.join(role).join("IDENTITY.md"),
            &default_agent_prompt(role),
        )?;
    }
    for (role, kind) in &role_kinds {
        if *kind == Some(OnboardingAgentKind::Secretary) {
            prompt_secretary_answers(role, provider)?;
        }
    }

    let home = dirs::home_dir().ok_or("Error: cannot determine home directory")?;
    let bin_dir = root.join("bin");
    let agentdesk_bin = bin_dir.join("agentdesk");
    create_dir(&bin_dir)?;
    if !agentdesk_bin.exists()
        && let Ok(current_exe) = std::env::current_exe()
    {
        match crate::services::running_binary::copy_current_to(&current_exe, &agentdesk_bin) {
            Ok(_) => println!("  [OK] {}", agentdesk_bin.display()),
            Err(e) => eprintln!("  [WARN] 바이너리 복사 실패: {e} — 수동으로 복사하세요"),
        }
    }
    #[cfg(unix)]
    {
        let wrapper_path = ensure_global_agentdesk_cli(&home)
            .map_err(|e| format!("Failed to install global agentdesk CLI: {e}"))?;
        println!("  [OK] {}", wrapper_path.display());
    }
    install_service(&home, &agentdesk_bin, reconfigure)
        .map_err(|e| format!("서비스 등록 실패: {e}"))?;

    println!("\n═══════════════════════════════════════");
    println!("  초기 설정 완료!");
    println!("═══════════════════════════════════════");
    println!("\n생성된 파일:");
    println!("  {} (org.yaml)", org_path.display());
    println!("  {} (agentdesk.yaml)", agentdesk_config_path.display());
    println!("  {} (agents)", agents_root.display());
    println!("\n다음 단계:");
    println!("  1. 프롬프트 파일을 편집하여 에이전트 성격을 정의하세요");
    println!("  2. Discord에서 봇에게 메시지를 보내 동작을 확인하세요");
    println!("  3. `agentdesk doctor`로 기능마다 상태와 고칠 명령을 확인하세요");
    println!("  4. 기억 저장소(AnchorMind)는 대시보드의 처음 설정에서 연결할 수 있어요");
    Ok(())
}

fn create_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path)
        .map_err(|e| format!("Failed to create directory {}: {e}", path.display()))
}

fn write_prompt_if_missing(path: &Path, content: &str) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    fs::write(path, content).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    println!("  [OK] {}", path.display());
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn handle_emit_launchd_plist(args: &EmitLaunchdPlistArgs) -> Result<(), String> {
    let home = args.home.clone().or_else(dirs::home_dir).ok_or_else(|| {
        "Failed to resolve home directory for launchd plist rendering".to_string()
    })?;
    let root_dir = args
        .root_dir
        .clone()
        .unwrap_or_else(|| default_launchd_root_dir(&home, args.flavor));
    let agentdesk_bin = match args.agentdesk_bin.clone() {
        Some(path) => path,
        None => std::env::current_exe()
            .map_err(|e| format!("Failed to resolve current agentdesk executable: {e}"))?,
    };
    let plist = generate_launchd_plist_for_flavor_with_root(
        args.flavor,
        &home,
        &agentdesk_bin,
        &root_dir,
        args.label.as_deref(),
    );

    if let Some(output_path) = &args.output {
        if let Some(parent) = output_path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create plist output directory {}: {e}",
                    parent.display()
                )
            })?;
        }
        fs::write(output_path, plist).map_err(|e| {
            format!(
                "Failed to write launchd plist to {}: {e}",
                output_path.display()
            )
        })?;
    } else {
        print!("{plist}");
    }

    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn handle_emit_launchd_plist(_args: &EmitLaunchdPlistArgs) -> Result<(), String> {
    Err("emit-launchd-plist is only supported on macOS".to_string())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_config(root: &Path, token: &str, provider: &str, reconfigure: bool) -> PathBuf {
        init::PrimaryBot {
            guild_id: "12345678901234567",
            token,
            provider,
            owner_id: None,
            engine: None,
        }
        .write_config(
            root,
            &[init::InitChannel {
                id: "101".into(),
                name: "help".into(),
                role: "assistant".into(),
            }],
            &BTreeMap::new(),
            &crate::config::DatabaseConfig::default(),
            reconfigure,
        )
        .unwrap()
    }

    #[test]
    fn cli_init_can_finish_without_installing_any_recommendation() {
        let programs = ["gh", "cua-driver", "ego-browser", "tailscale"]
            .map(|id| onboarding::dependencies::program(id).unwrap());
        let choice = offer_programs(programs.to_vec(), |_, options| {
            options
                .iter()
                .position(|label| *label == "모두 건너뛰기")
                .unwrap()
        });
        assert!(choice.is_none());
    }

    #[test]
    fn cli_init_postgres_failure_explains_the_cause_without_credentials() {
        use crate::db::postgres::PgConnectFailure;
        let error = PgConnectFailure::other(
            r#"password authentication failed for user "agentdesk" via postgres://user:other@localhost/db password="private fixture""#,
        );
        let shown = postgres_setup_error(&error, Some("agentdesk"));
        assert!(shown.contains(r#"authentication failed for user "agentdesk""#));
        assert!(!shown.contains("private fixture"));
        assert!(!shown.contains("other"));

        let missing = PgConnectFailure::other(r#"database "agentdesk" does not exist"#);
        let shown = postgres_setup_error(&missing, Some("agentdesk"));
        assert!(shown.contains(r#"database "agentdesk" does not exist"#));
    }

    #[test]
    fn cli_init_provider_indices_resolve_to_canonical_provider_ids() {
        for index in 0..ProviderKind::cli_init_labels().len() {
            let expected = ProviderKind::provider_for_cli_init_index(index).unwrap();
            assert_eq!(
                ProviderKind::from_str(cli_init_provider_from_index(index)),
                Some(expected),
                "CLI init provider index {index} must resolve to a canonical provider id"
            );
        }
    }

    #[test]
    fn cli_init_config_persists_canonical_provider_ids() {
        let temp_dir = tempfile::tempdir().unwrap();
        let labels = ProviderKind::cli_init_labels();

        for index in 0..labels.len() {
            let root = temp_dir.path().join(index.to_string());
            let provider = cli_init_provider_from_index(index);
            let expected = ProviderKind::provider_for_cli_init_index(index).unwrap();
            let config_path = write_test_config(&root, "test-token", provider, false);
            let rendered = fs::read_to_string(config_path).unwrap();
            let config: crate::config::Config = serde_yaml::from_str(&rendered).unwrap();
            let persisted = config
                .discord
                .bots
                .get("provider")
                .and_then(|bot| bot.provider.as_deref());

            assert_eq!(persisted, Some(expected.as_str()));
            assert_ne!(persisted, Some(labels[index]));
            let bots = crate::services::discord::agentdesk_config::agent_bot_names(&config);
            assert!(bots.contains("provider"), "{provider}: {bots:?}");
            assert_eq!(config.agy_acp.enabled, provider == "antigravity");
        }
    }

    #[test]
    fn cli_init_reconfigure_preserves_and_explicitly_clears_agent_kind() {
        use crate::config::AgentKind;

        let root = tempfile::tempdir().unwrap();
        let setup = init::PrimaryBot {
            guild_id: "12345678901234567",
            token: "test-token",
            provider: "claude",
            owner_id: None,
            engine: None,
        };
        let write = |kinds: BTreeMap<String, Option<OnboardingAgentKind>>, reconfigure| {
            let channels: Vec<_> = [
                ("101", "assistant"),
                ("102", "assistant"),
                ("103", "developer"),
                ("104", "untouched"),
            ]
            .into_iter()
            .filter(|(_, role)| kinds.contains_key(*role))
            .map(|(id, role)| init::InitChannel {
                id: id.into(),
                name: role.into(),
                role: role.into(),
            })
            .collect();
            let (org, path, _) = setup
                .write_artifacts(
                    root.path(),
                    &channels,
                    &kinds,
                    "test",
                    &crate::config::DatabaseConfig::default(),
                    reconfigure,
                )
                .unwrap();
            let yaml: serde_yaml::Value =
                serde_yaml::from_str(&fs::read_to_string(org).unwrap()).unwrap();
            assert_eq!(
                yaml["channels"]["by_id"]["101"]["agent"].as_str(),
                Some("assistant")
            );
            assert_eq!(
                yaml["channels"]["by_id"]["102"]["agent"].as_str(),
                Some("assistant")
            );
            assert_eq!(
                yaml["channels"]["by_id"]["104"]["agent"].as_str(),
                Some("untouched")
            );
            crate::config::load_from_path(&path).unwrap()
        };
        let mut first = write(
            BTreeMap::from([
                ("assistant".into(), Some(OnboardingAgentKind::Secretary)),
                ("developer".into(), None),
                ("untouched".into(), Some(OnboardingAgentKind::Secretary)),
            ]),
            false,
        );
        assert_eq!(
            first.secretary_scope(101, Some("assistant")),
            Some(crate::config::SecretaryScope::Agent)
        );
        assert_eq!(
            first.secretary_scope(102, Some("assistant")),
            Some(crate::config::SecretaryScope::Agent)
        );
        assert_eq!(first.secretary_scope(103, Some("developer")), None);
        let assistant = first
            .agents
            .iter_mut()
            .find(|agent| agent.id == "assistant");
        let channels = &mut assistant.unwrap().channels;
        let mut edited = channels.get("claude").unwrap().clone();
        assert_eq!(edited.id.as_deref(), Some("101"));
        edited.aliases = vec!["helper".into()];
        edited.workspace = Some("/example/kept".into());
        channels.insert("claude", edited);
        let path = crate::config::config_path::config_path_in(root.path());
        crate::config::test_env::assert_test_config_write_within_root(root.path(), &path);
        crate::config::save_to_path(&path, &first).unwrap();
        for _ in 0..2 {
            let preserved = write(BTreeMap::from([("assistant".into(), None)]), true);
            assert_eq!(preserved.agents, first.agents);
        }
        let cleared = write(
            BTreeMap::from([("assistant".into(), Some(OnboardingAgentKind::General))]),
            true,
        );
        assert_eq!(cleared.secretary_scope(101, Some("assistant")), None);
        let mut expected = first.agents;
        expected
            .iter_mut()
            .find(|agent| agent.id == "assistant")
            .unwrap()
            .kind = None;
        assert_eq!(cleared.agents, expected);
        assert_eq!(
            cleared
                .agents
                .iter()
                .find(|agent| agent.id == "untouched")
                .unwrap()
                .kind,
            Some(AgentKind::Secretary)
        );
    }

    #[test]
    fn secretary_answers_reach_the_assembled_prompt_and_blanks_leave_it_unchanged() {
        use crate::services::channel_roles::SettingsChannel;
        use crate::services::discord::prompt_builder::{DispatchProfile, build_system_prompt};
        use poise::serenity_prelude::ChannelId;

        for (answers, lines) in [
            (
                ["대장", "존댓말", "한국어", "Asia/Seoul", "낮음"],
                &[
                    "- 사용자를 부르는 호칭은 “대장”입니다.",
                    "- 말투는 “존댓말”입니다.",
                    "- 답할 때 쓰는 언어는 “한국어”입니다.",
                    "- 날짜와 시간의 기준 시간대는 “Asia/Seoul”입니다.",
                    "- 먼저 제안하는 강도는 “낮음”입니다.",
                ][..],
            ),
            ([""; 5], &[][..]),
        ] {
            let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let write = |provider, reconfigure| {
                let setup = init::PrimaryBot {
                    guild_id: "123",
                    token: "fixture",
                    provider,
                    owner_id: None,
                    engine: None,
                };
                setup
                    .write_artifacts(
                        root.path(),
                        &[init::InitChannel {
                            id: "101".into(),
                            name: "help".into(),
                            role: "assistant".into(),
                        }],
                        &BTreeMap::from([(
                            "assistant".into(),
                            Some(OnboardingAgentKind::Secretary),
                        )]),
                        "test",
                        &crate::config::DatabaseConfig::default(),
                        reconfigure,
                    )
                    .unwrap()
                    .1
            };
            let config_path = write("claude", false);
            let channel = ChannelId::new(101);
            let settings = SettingsChannel::of(channel, Some("help"));
            let binding = crate::services::discord::settings::resolve_role_binding(&settings);
            let binding = binding.expect("the new channel is bound");
            let path = crate::services::agent_prompt::resolve_agent_prompt_path(
                "assistant",
                Some("claude"),
            )
            .unwrap();
            assert_eq!(Path::new(&binding.prompt_file), path);
            secretary::save(&path, &default_agent_prompt("assistant"), &[]).unwrap();
            let assembled = || {
                build_system_prompt(
                    "ctx",
                    &[],
                    "/tmp",
                    channel,
                    "tok",
                    Some(&binding),
                    DispatchProfile::Full,
                    None,
                    None,
                    None,
                    false,
                    false,
                )
            };
            let before = assembled();
            assert!(before.contains("- role: assistant"), "{before}");
            let answers = answers.map(|answer| Some(answer.to_owned()));
            secretary::save(&path, "", &answers).unwrap();
            let after = assembled();
            assert_eq!(after == before, lines.is_empty());
            assert!(after.contains(&lines.join("\n")), "{after}");
            secretary::save(&path, "", &[""; 5].map(|answer| Some(answer.to_owned()))).unwrap();
            assert_eq!(assembled(), before);

            let mut config = crate::config::load_from_path(&config_path).unwrap();
            let channels = &mut config.agents[0].channels;
            let mut old = channels.get("claude").unwrap().clone();
            old.aliases = vec!["helper".into()];
            old.workspace = Some("/example/kept".into());
            let mut other = old.clone();
            other.id = Some("999".into());
            channels.insert("claude", old);
            channels.insert("antigravity", other.clone());
            crate::config::test_env::assert_test_config_write_within_root(
                root.path(),
                &config_path,
            );
            crate::config::save_to_path(&config_path, &config).unwrap();
            write("codex", true);
            let bot = crate::services::discord::settings::load_bot_settings("fixture");
            assert_eq!(
                crate::services::discord::settings::validate_bot_channel_routing(
                    &bot,
                    &ProviderKind::Codex,
                    channel,
                    Some("help"),
                    false,
                ),
                Ok(())
            );
            let agent = &crate::config::load_from_path(&config_path).unwrap().agents[0];
            assert_eq!(agent.provider, "codex");
            assert_eq!(agent.channels.get("claude"), None);
            assert_eq!(agent.channels.get("antigravity"), Some(&other));
            let codex = agent.channels.get("codex").unwrap();
            assert_eq!(codex.aliases, ["helper"]);
            assert_eq!(codex.workspace.as_deref(), Some("/example/kept"));
        }
    }

    #[test]
    fn cli_init_reconfigure_keeps_disk_secrets_and_writes_command_token() {
        use crate::config::disk_write::test_support::*;
        let root = tempfile::tempdir().unwrap();
        write_secret_config(&crate::config::config_path::config_path_in(root.path()), "");

        let config_path = write_test_config(root.path(), "command-secret-token", "claude", true);

        assert_secrets_on_disk(&config_path);
        let raw: serde_yaml::Value =
            serde_yaml::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(
            raw["discord"]["bots"]["provider"]["token"].as_str(),
            Some("command-secret-token")
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod launchd_plist_tests {
    use super::*;

    fn assert_launchd_program_arguments(plist: &str, bin: &Path) {
        let temp_dir = tempfile::tempdir().unwrap();
        let path = temp_dir.path().join("arguments.plist");
        fs::write(&path, plist).unwrap();
        let output = std::process::Command::new("plutil")
            .args(["-extract", "ProgramArguments", "json", "-o", "-"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        let arguments: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            arguments,
            [bin.to_string_lossy().into_owned(), "dcserver".into()]
        );
    }

    fn assert_plist_xml_valid(plist: &str) {
        let temp_dir = tempfile::tempdir().unwrap();
        let plist_path = temp_dir.path().join("agentdesk.plist");
        fs::write(&plist_path, plist).unwrap();
        let status = std::process::Command::new("plutil")
            .args(["-lint", plist_path.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(status.success(), "plist should pass plutil validation");
    }

    #[test]
    fn clamp_launchd_nofile_soft_limit_never_exceeds_host_hard_limit() {
        assert_eq!(
            clamp_launchd_nofile_soft_limit(LAUNCHD_NOFILE_SOFT_LIMIT_TARGET * 2),
            Some(LAUNCHD_NOFILE_SOFT_LIMIT_TARGET)
        );
        assert_eq!(
            clamp_launchd_nofile_soft_limit(LAUNCHD_NOFILE_SOFT_LIMIT_TARGET - 1),
            Some(LAUNCHD_NOFILE_SOFT_LIMIT_TARGET - 1)
        );
        assert_eq!(clamp_launchd_nofile_soft_limit(0), None);
    }

    #[test]
    fn generate_launchd_plist_release_sets_clamped_soft_number_of_files_limit() {
        let temp_dir = tempfile::tempdir().unwrap();
        let home = temp_dir.path().join("home");
        let root_dir = home.join(".adk").join("release");
        let plist = generate_launchd_plist_for_flavor_with_root(
            LaunchdPlistFlavorArg::Release,
            &home,
            &root_dir.join("bin").join("agentdesk"),
            &root_dir,
            None,
        );

        assert!(!plist.contains("<key>HardResourceLimits</key>"));
        if let Some(expected_soft_limit) = launchd_nofile_soft_limit() {
            assert!(plist.contains("<key>SoftResourceLimits</key>"));
            assert_eq!(plist.matches("<key>NumberOfFiles</key>").count(), 1);
            assert!(plist.contains(&format!("<integer>{expected_soft_limit}</integer>")));
        } else {
            assert!(!plist.contains("<key>SoftResourceLimits</key>"));
            assert_eq!(plist.matches("<key>NumberOfFiles</key>").count(), 0);
        }
        assert_launchd_program_arguments(&plist, &root_dir.join("bin").join("agentdesk"));
        assert_plist_xml_valid(&plist);
    }

    #[test]
    fn generate_launchd_plist_uses_requested_fresh_home_and_root_only() {
        let temp_dir = tempfile::tempdir().unwrap();
        let home = temp_dir.path().join("fresh-home");
        let root_dir = temp_dir.path().join("fresh-runtime");
        let agentdesk_bin = root_dir.join("bin").join("agentdesk");
        let plist = generate_launchd_plist_for_flavor_with_root(
            LaunchdPlistFlavorArg::Release,
            &home,
            &agentdesk_bin,
            &root_dir,
            None,
        );

        assert!(plist.contains(&format!("<string>{}</string>", home.display())));
        assert!(plist.contains(&format!("<string>{}</string>", root_dir.display())));
        assert!(plist.contains(&format!("<string>{}</string>", agentdesk_bin.display())));
        assert!(plist.contains("<key>AGENTDESK_ROOT_DIR</key>"));
        assert!(plist.contains("<key>ProcessType</key><string>Interactive</string>"));
        assert!(!plist.contains("/Users/user") && !plist.contains("/Users/user"));
        assert_launchd_program_arguments(&plist, &agentdesk_bin);
        assert_plist_xml_valid(&plist);
    }
}

#[cfg(target_os = "macos")]
fn install_service(home: &Path, agentdesk_bin: &Path, reconfigure: bool) -> Result<(), String> {
    let flavor = LaunchdPlistFlavorArg::Release;
    let plist_content = generate_launchd_plist(home, agentdesk_bin);
    let launch_agents = home.join("Library").join("LaunchAgents");
    fs::create_dir_all(&launch_agents)
        .map_err(|e| format!("Failed to create LaunchAgents directory: {e}"))?;
    let plist_filename = format!("{}.plist", launchd_label(flavor));
    let plist_path = launch_agents.join(&plist_filename);
    init::write_with_backup(&plist_path, &plist_content, reconfigure)
        .map_err(|e| format!("Failed to write plist {}: {e}", plist_path.display()))?;
    println!("  [OK] {}", plist_path.display());

    let load_answer = prompt_line("\ndcserver를 지금 시작할까요? (Y/n): ");
    if load_answer.is_empty() || load_answer.to_lowercase().starts_with('y') {
        let label = dcserver::AGENTDESK_DCSERVER_LAUNCHD_LABEL;
        let domain = dcserver::current_launchd_domain().ok_or_else(|| {
            "launchd domain을 확인할 수 없습니다 — 수동으로 launchctl을 실행하세요".to_string()
        })?;
        if dcserver::is_launchd_job_loaded(label) {
            let _ = std::process::Command::new("launchctl")
                .args([
                    "bootout",
                    &domain,
                    &plist_path.to_string_lossy().to_string(),
                ])
                .status();
        }
        let status = std::process::Command::new("launchctl")
            .args([
                "bootstrap",
                &domain,
                &plist_path.to_string_lossy().to_string(),
            ])
            .status();
        match status {
            Ok(s) if s.success() => println!("  [OK] dcserver 시작됨"),
            _ => println!(
                "  [WARN] launchd 등록 실패 — 수동으로 실행: launchctl bootstrap {} {}",
                domain,
                plist_path.display()
            ),
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_service(home: &Path, agentdesk_bin: &Path, _reconfigure: bool) -> Result<(), String> {
    let service_name = "agentdesk-dcserver";
    let root_dir =
        crate::config::runtime_root().unwrap_or_else(|| home.join(".adk").join("release"));
    let logs_dir = root_dir.join("logs");
    fs::create_dir_all(&logs_dir).map_err(|e| format!("Failed to create logs directory: {e}"))?;
    let unit_content = format!(
        "[Unit]\n\
         Description=AgentDesk Discord Control Server\n\
         After=network.target\n\n\
         [Service]\n\
         Type=simple\n\
         ExecStart={bin} dcserver\n\
         Restart=always\n\
         RestartSec=5\n\
         Environment=AGENTDESK_ROOT_DIR={root}\n\
         StandardOutput=append:{logs}/dcserver.launchd.stdout.log\n\
         StandardError=append:{logs}/dcserver.launchd.stderr.log\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        bin = agentdesk_bin.display(),
        root = root_dir.display(),
        logs = logs_dir.display()
    );

    let user_systemd = home.join(".config").join("systemd").join("user");
    fs::create_dir_all(&user_systemd)
        .map_err(|e| format!("Failed to create systemd user directory: {e}"))?;
    let unit_path = user_systemd.join(format!("{service_name}.service"));
    fs::write(&unit_path, &unit_content)
        .map_err(|e| format!("Failed to write systemd unit {}: {e}", unit_path.display()))?;
    println!("  [OK] {}", unit_path.display());

    let load_answer = prompt_line("\ndcserver를 지금 시작할까요? (Y/n): ");
    if load_answer.is_empty() || load_answer.to_lowercase().starts_with('y') {
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .status();
        let status = std::process::Command::new("systemctl")
            .args(["--user", "enable", "--now", service_name])
            .status();
        match status {
            Ok(s) if s.success() => println!("  [OK] dcserver 시작됨 (systemd)"),
            _ => println!(
                "  [WARN] systemd 등록 실패 — 수동: systemctl --user enable --now {service_name}"
            ),
        }
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn install_service(_home: &Path, agentdesk_bin: &Path, _reconfigure: bool) -> Result<(), String> {
    let service_name = "AgentDeskDcserver";
    let root_dir = crate::config::runtime_root().unwrap_or_else(|| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".adk")
            .join("release")
    });
    let logs_dir = root_dir.join("logs");
    fs::create_dir_all(&logs_dir).map_err(|e| format!("Failed to create logs directory: {e}"))?;

    println!("  Windows 서비스 등록:");
    println!("  NSSM 사용 시:");
    println!(
        "    nssm install {service_name} \"{}\" dcserver",
        agentdesk_bin.display()
    );
    println!(
        "    nssm set {service_name} AppStdout \"{}\"",
        logs_dir.join("dcserver.stdout.log").display()
    );
    println!(
        "    nssm set {service_name} AppStderr \"{}\"",
        logs_dir.join("dcserver.stderr.log").display()
    );
    println!("    nssm start {service_name}");
    println!("  sc.exe 사용 시:");
    println!(
        "    sc create {service_name} binPath=\"{} dcserver\" start=auto",
        agentdesk_bin.display()
    );
    println!("    sc start {service_name}");

    let load_answer = prompt_line("\nNSSM으로 지금 등록할까요? (y/N): ");
    if load_answer.to_lowercase().starts_with('y') {
        let status = std::process::Command::new("nssm")
            .args([
                "install",
                service_name,
                &agentdesk_bin.to_string_lossy(),
                "dcserver",
            ])
            .status();
        match status {
            Ok(s) if s.success() => {
                let stdout_log = logs_dir.join("dcserver.stdout.log");
                let stderr_log = logs_dir.join("dcserver.stderr.log");
                let _ = std::process::Command::new("nssm")
                    .args([
                        "set",
                        service_name,
                        "AppStdout",
                        &stdout_log.to_string_lossy(),
                    ])
                    .status();
                let _ = std::process::Command::new("nssm")
                    .args([
                        "set",
                        service_name,
                        "AppStderr",
                        &stderr_log.to_string_lossy(),
                    ])
                    .status();
                let _ = std::process::Command::new("nssm")
                    .args(["start", service_name])
                    .status();
                println!("  [OK] dcserver 시작됨 (NSSM)");
            }
            _ => println!("  [WARN] NSSM 등록 실패 — nssm이 설치되어 있는지 확인하세요"),
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn install_service(_home: &Path, agentdesk_bin: &Path, _reconfigure: bool) -> Result<(), String> {
    println!("  이 플랫폼에서는 자동 서비스 등록이 지원되지 않습니다.");
    println!("  수동으로 실행: {} dcserver", agentdesk_bin.display());
    Ok(())
}
