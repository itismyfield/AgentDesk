use crate::services::onboarding::{init, steps};
use serde_json::Value;
#[cfg(target_os = "macos")]
use std::fmt::Write as FmtWrite;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "macos")]
use super::args::LaunchdPlistFlavorArg;
use super::args::{EmitLaunchdPlistArgs, finish, reject_input};
use super::dcserver;

fn read_input(path: &Path) -> Option<Value> {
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
    let (reply, start) = result.unwrap_or_else(|reply| finish(reply));
    let base = crate::config::runtime_config().server.local_base_url();
    let get = |path: &str| super::client::get_json_at(&base, path).ok();
    let result = ensure_started(start, get, dcserver::dcserver_process_running, activate);
    finish(result.err().unwrap_or((0, reply)))
}

fn ensure_started(
    start: bool,
    get: impl Fn(&str) -> Option<Value>,
    active: impl FnOnce() -> bool,
    activate: impl FnOnce(bool) -> bool,
) -> Result<(), steps::Reply> {
    let running = || get("/api/health").is_some();
    let changed = get("/api/onboarding/status").is_some_and(|s| s["bot_restart_required"] == true);
    if changed || !running() {
        let wait = |action| Err(steps::waiting("start", action));
        if !start {
            return wait("Approve service registration with start=true or run agentdesk dcserver");
        }
        let active = active();
        if (changed || !active) && !activate(active) {
            let action = "Check the service and binary, then run agentdesk onboarding again";
            return Err(steps::failed("start", action));
        }
        if !running() {
            return wait("Check startup with agentdesk doctor and rerun agentdesk onboarding");
        }
    }
    Ok(())
}

fn activate(restart: bool) -> bool {
    if !restart {
        return register().is_ok();
    }
    dcserver::kickstart_launchd_job(&dcserver::current_dcserver_launchd_label())
        || dcserver::restart_systemd_service()
        || dcserver::restart_windows_service()
}

fn register() -> Result<(), String> {
    crate::config::test_instance::environment::refuse_service_management()
        .map_err(|_| "isolated test")?;
    let home = dirs::home_dir().ok_or("home")?;
    let root = crate::config::runtime_root().ok_or("root")?;
    let bin_dir = root.join("bin");
    let bin = bin_dir
        .join("agentdesk")
        .with_extension(std::env::consts::EXE_EXTENSION);
    fs::create_dir_all(root.join("logs")).map_err(|e| e.to_string())?;
    if !bin.exists() {
        fs::create_dir_all(bin_dir).map_err(|e| e.to_string())?;
        let source = std::env::current_exe().map_err(|e| e.to_string())?;
        crate::services::running_binary::copy_current_to(&source, &bin)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    ensure_global_agentdesk_cli(&home, &bin).map_err(|e| e.to_string())?;
    install_service(&home, &bin, &root)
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

    use crate::services::onboarding::{fixture as init, init::OnboardingAgentKind};
    use std::collections::BTreeMap;

    #[cfg(windows)]
    pub(super) fn nssm(command: &Command) -> Result<(), String> {
        let root = crate::config::runtime_root().unwrap();
        let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
        match args.as_slice() {
            ["install", "AgentDeskDcserver", exe, "dcserver"] => {
                fs::write(root.join("Application"), exe)
            }
            ["set", "AgentDeskDcserver", key, value] => {
                fs::write(root.join(key), value.strip_prefix('+').unwrap_or(value))
            }
            ["start", "AgentDeskDcserver"] => return Ok(()),
            _ => return Err(format!("unexpected NSSM arguments {args:?}")),
        }
        .map_err(|e| e.to_string())
    }

    #[cfg(windows)]
    #[test]
    fn windows_registration_uses_installed_exe_and_runtime_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("runtime dir");
        let _env = crate::config::set_agentdesk_root_for_test(&root);
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("agentdesk.exe");
        fs::write(&exe, "installed").unwrap();
        register().unwrap();
        let read = |key: &str| fs::read_to_string(root.join(key)).unwrap_or_default();
        let application = PathBuf::from(read("Application"));
        let environment = format!("AGENTDESK_ROOT_DIR={}", root.display());
        assert_eq!(
            (application, read("AppEnvironmentExtra")),
            (exe.clone(), environment)
        );
        assert_eq!(fs::read(exe).unwrap(), b"installed");
        assert!(!bin.join("agentdesk").exists());
    }

    #[test]
    fn start_after_saving_bots_restarts_only_the_outdated_service() {
        use crate::config::{Config, TestRuntimeRootGuard};
        use crate::server::routes::{AppState, onboarding::status};
        let root = TestRuntimeRootGuard::with_env_lock();
        let path = root.path().join("setup.yaml");
        let _config = root.set_value("AGENTDESK_CONFIG", path.to_str().unwrap());
        let mut saved = Config::default();
        saved
            .discord
            .upsert_provider_bot("provider", "sample", "codex");
        crate::config::save_to_path(&path, &saved).unwrap();
        let mut previous = saved.clone();
        previous
            .discord
            .upsert_provider_bot("provider", "previous", "codex");
        for (boot, needs_restart) in [(saved, false), (Config::default(), true), (previous, true)] {
            let state = AppState {
                config: boot.into(),
                pg_pool: None,
                broadcast_tx: crate::eventbus::new_broadcast(),
                batch_buffer: Default::default(),
                health_registry: None,
                cluster_instance_id: None,
            };
            let (_, axum::Json(status)) =
                futures::executor::block_on(status(axum::extract::State(state))).unwrap();
            let online = std::cell::Cell::new(false);
            let get = |path: &str| match path {
                "/api/onboarding/status" => Some(serde_json::json!(status)),
                "/api/health" => online.get().then_some(serde_json::json!({"ok": true})),
                _ => None,
            };
            let activate = |restart: bool| {
                assert!(restart);
                online.set(true);
                true
            };
            let waiting = ensure_started(false, get, || true, activate).unwrap_err();
            assert_eq!((waiting.0, online.get()), (3, false));
            let result = ensure_started(true, get, || true, activate);
            assert_eq!(
                (result.err().map(|r| r.0), online.get()),
                (if needs_restart { None } else { Some(3) }, needs_restart)
            );
        }
        let starting = ensure_started(true, |_| None, || true, |_| panic!("still starting"));
        assert_eq!(starting.unwrap_err().0, 3);
    }

    #[cfg(unix)]
    #[test]
    fn repeat_start_without_root_recognizes_only_the_default_service() {
        use crate::config::{TestEnvVarGuard, runtime_root};
        use crate::test_support::wait::{WAIT_CAP, join_within};
        use std::os::unix::{fs::PermissionsExt, process::CommandExt};
        let bin = tempfile::tempdir().unwrap();
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _unset = TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_ROOT_DIR");
        let root = runtime_root().unwrap();
        fs::write(bin.path().join("dcserver"), "read input\n").unwrap();
        let mut children = ["", "/", "-other", " copy", " OTHER=value"].map(|suffix| {
            Command::new("/bin/sh")
                .arg0("agentdesk")
                .arg("dcserver")
                .current_dir(bin.path())
                .env_clear()
                .env("AGENTDESK_ROOT_DIR", format!("{}{suffix}", root.display()))
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        });
        let ids = children.each_ref().map(|child| child.id());
        let mut script = String::from("#!/bin/sh\n");
        for pid in ids {
            script.push_str(&format!("echo {pid}\n"));
        }
        let path = bin.path().join("pgrep");
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        let _path = TestEnvVarGuard::prepend_path_after_shared_test_env_lock(bin.path());
        let found = crate::cli::dcserver::dcserver_instance_pids();
        let _explicit = TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            &root.join(""),
        );
        let explicit = crate::cli::dcserver::dcserver_instance_pids();
        join_within(
            std::thread::spawn(move || {
                for child in &mut children {
                    child.wait().unwrap();
                }
            }),
            WAIT_CAP,
        );
        assert_eq!(found, ids[..2]);
        assert_eq!(explicit, ids[..2]);
    }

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
    #[cfg(all(test, windows))]
    if command.get_program() == "nssm" {
        return tests::nssm(command);
    }
    if command.output().is_ok_and(|r| r.status.success()) {
        Ok(())
    } else {
        Err(command.get_program().to_string_lossy().into_owned())
    }
}

#[cfg(target_os = "macos")]
fn install_service(home: &Path, bin: &Path, root: &Path) -> Result<(), String> {
    let service = |args: &[&str]| run_service_command(Command::new("launchctl").args(args));
    let domain = dcserver::current_launchd_domain().ok_or("launchd")?;
    let label = dcserver::AGENTDESK_DCSERVER_LAUNCHD_LABEL;
    let path = home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    let plist = generate_launchd_plist_for_flavor_with_root(
        LaunchdPlistFlavorArg::Release,
        home,
        bin,
        root,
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
fn install_service(home: &Path, agentdesk_bin: &Path, root_dir: &Path) -> Result<(), String> {
    let service = |args: &[&str]| run_service_command(Command::new("systemctl").args(args));
    let service_name = "agentdesk-dcserver";
    let logs_dir = root_dir.join("logs");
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
    service(&["--user", "enable", service_name])?;
    super::systemd::check_wsl_restart()?;
    service(&["--user", "start", service_name])
}

#[cfg(target_os = "windows")]
fn install_service(_home: &Path, bin: &Path, root: &Path) -> Result<(), String> {
    let service = |args: &[&str]| run_service_command(Command::new("nssm").args(args));
    let name = "AgentDeskDcserver";
    let installed = dcserver::is_windows_service_installed();
    if installed {
        service(&["set", name, "Application", &bin.to_string_lossy()])?;
    } else {
        service(&["install", name, &bin.to_string_lossy(), "dcserver"])?;
    }
    let prefix = if installed { "+" } else { "" };
    let env = format!("{prefix}AGENTDESK_ROOT_DIR={}", root.display());
    service(&["set", name, "AppEnvironmentExtra", &env])?;
    for (key, file) in [
        ("AppStdout", "dcserver.stdout.log"),
        ("AppStderr", "dcserver.stderr.log"),
    ] {
        let path = root.join("logs").join(file);
        service(&["set", name, key, &path.to_string_lossy()])?;
    }
    service(&["start", name])
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn install_service(_: &Path, _: &Path, _: &Path) -> Result<(), String> {
    Err("manual service".into())
}
