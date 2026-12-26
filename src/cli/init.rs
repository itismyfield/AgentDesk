use crate::services::onboarding::{init, steps};
#[cfg(target_os = "macos")]
use std::fmt::Write as FmtWrite;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::args::{EmitLaunchdPlistArgs, finish, reject_input};
#[cfg(target_os = "macos")]
use super::{args::LaunchdPlistFlavorArg, dcserver};

fn read_input(path: &Path) -> Option<serde_json::Value> {
    let stream: Box<dyn Read> = if path == Path::new("-") {
        Box::new(io::stdin())
    } else {
        #[cfg(not(unix))]
        return None;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .ok()?;
            crate::utils::secret_file::private_directory::private_file(&file).ok()?;
            Box::new(file)
        }
    };
    let mut bytes = Vec::new();
    stream.take(131073).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 131072 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn onboarding(path: Option<&Path>) -> ! {
    let input = path.map(|p| read_input(p).unwrap_or_else(|| reject_input()));
    let Ok(runtime) = tokio::runtime::Runtime::new() else {
        finish(steps::failed("runtime", "Check process and memory limits"))
    };
    let result = runtime.block_on(steps::run(input));
    let (channel, start) = result.unwrap_or_else(|reply| finish(reply));
    let running = || {
        super::client::get_json_at(
            &crate::config::runtime_config().server.local_base_url(),
            "/api/health",
        )
        .is_ok()
    };
    if !running() {
        if !start {
            finish(steps::waiting(
                "start",
                "Approve service registration with start=true or run agentdesk dcserver",
            ))
        }
        if !super::dcserver::dcserver_process_running() && register().is_err() {
            finish(steps::failed(
                "start",
                "Check the service and binary, then run agentdesk onboarding again",
            ))
        }
        if !running() {
            finish(steps::waiting(
                "start",
                "Check startup with agentdesk doctor and rerun agentdesk onboarding",
            ))
        }
    }
    finish((
        0,
        serde_json::json!({"state":"saved","next":"first_reply","action":format!("Send a message, then verify the bot reply with agentdesk discord read {channel}")}),
    ))
}

fn register() -> Result<(), String> {
    crate::config::test_instance::environment::refuse_service_management()
        .map_err(|_| "isolated test")?;
    let home = dirs::home_dir().ok_or("home")?;
    let root = crate::config::runtime_root().ok_or("root")?;
    let bin = root.join("bin/agentdesk");
    fs::create_dir_all(root.join("logs")).map_err(|e| e.to_string())?;
    if !bin.exists() {
        fs::create_dir_all(root.join("bin")).map_err(|e| e.to_string())?;
        let source = std::env::current_exe().map_err(|e| e.to_string())?;
        crate::services::running_binary::copy_current_to(&source, &bin)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    ensure_global_agentdesk_cli(&home, &bin).map_err(|e| e.to_string())?;
    install_service(&home, &bin)
}

#[cfg(unix)]
fn ensure_global_agentdesk_cli(home: &Path, bin: &Path) -> io::Result<()> {
    let dirs = [home.join("bin"), home.join(".local/bin")];
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dir = std::env::split_paths(&path)
        .find(|p| dirs.contains(p))
        .unwrap_or_else(|| dirs[0].clone());
    fs::create_dir_all(&dir)?;
    let link = dir.join("agentdesk");
    if !link.try_exists()? {
        std::os::unix::fs::symlink(bin.canonicalize()?, link)?;
    }
    Ok(())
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

    use crate::services::onboarding::{fixture as init, init::OnboardingAgentKind, secretary};
    use crate::services::provider::ProviderKind;
    use std::collections::BTreeMap;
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
    fn cli_init_config_persists_canonical_provider_ids() {
        let temp_dir = tempfile::tempdir().unwrap();
        let labels = ProviderKind::cli_init_labels();

        for index in 0..labels.len() {
            let root = temp_dir.path().join(index.to_string());
            let provider = ProviderKind::provider_for_cli_init_index(index).unwrap();
            let provider = provider.as_str();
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

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn run_service_command(command: &mut Command) -> Result<(), String> {
    if command.output().is_ok_and(|r| r.status.success()) {
        Ok(())
    } else {
        Err(command.get_program().to_string_lossy().into_owned())
    }
}

#[cfg(target_os = "macos")]
fn install_service(home: &Path, bin: &Path) -> Result<(), String> {
    let service = |args: &[&str]| run_service_command(Command::new("launchctl").args(args));
    let domain = dcserver::current_launchd_domain().ok_or("launchd")?;
    let label = dcserver::AGENTDESK_DCSERVER_LAUNCHD_LABEL;
    let path = home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let root = crate::config::runtime_root().ok_or("root")?;
    let plist = generate_launchd_plist_for_flavor_with_root(
        LaunchdPlistFlavorArg::Release,
        home,
        bin,
        &root,
        None,
    );
    init::write_with_backup(&path, &plist).map_err(|e| e.to_string())?;
    let file = path.to_str().ok_or("plist")?;
    if dcserver::is_launchd_job_loaded(label) {
        service(&["bootout", &domain, file])?;
    }
    service(&["bootstrap", &domain, file])
}

#[cfg(target_os = "linux")]
fn install_service(home: &Path, agentdesk_bin: &Path) -> Result<(), String> {
    let service = |args: &[&str]| run_service_command(Command::new("systemctl").args(args));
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
    init::write_with_backup(&unit_path, &unit_content).map_err(|e| e.to_string())?;
    service(&["--user", "daemon-reload"])?;
    service(&["--user", "enable", "--now", service_name])
}

#[cfg(target_os = "windows")]
fn install_service(_home: &Path, bin: &Path) -> Result<(), String> {
    let service = |args: &[&str]| run_service_command(Command::new("nssm").args(args));
    let name = "AgentDeskDcserver";
    if !super::dcserver::is_windows_service_installed() {
        service(&["install", name, &bin.to_string_lossy(), "dcserver"])?;
    }
    for (key, file) in [
        ("AppStdout", "dcserver.stdout.log"),
        ("AppStderr", "dcserver.stderr.log"),
    ] {
        let path = crate::config::runtime_root()
            .ok_or("root")?
            .join("logs")
            .join(file);
        service(&["set", name, key, &path.to_string_lossy()])?;
    }
    service(&["start", name])
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn install_service(_: &Path, _: &Path) -> Result<(), String> {
    Err("manual service".into())
}
