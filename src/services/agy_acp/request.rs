use std::path::PathBuf;
use std::time::Duration;

use crate::domain::provider::ProviderKind;
use crate::domain::provider_auth_profile::ProviderAuthOverlay;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolPolicy {
    #[default]
    ProviderDefault,
    ReadOnly,
}

impl ToolPolicy {
    pub fn from_legacy_allowed_tools(allowed_tools: &[String]) -> Self {
        let mut tools = allowed_tools
            .iter()
            .map(|tool| tool.trim())
            .filter(|tool| !tool.is_empty())
            .peekable();
        if tools.peek().is_some()
            && tools
                .all(|tool| matches!(tool.to_ascii_lowercase().as_str(), "read" | "grep" | "glob"))
        {
            Self::ReadOnly
        } else {
            Self::ProviderDefault
        }
    }
}

pub type CodeMode = fn(&ProviderTurnRequest, u64, Option<&str>) -> Result<Option<bool>, String>;

#[derive(Clone)]
pub struct ProviderTurnRequest {
    pub provider: ProviderKind,
    pub prompt: String,
    pub system_prompt: Option<String>,
    pub tool_policy: ToolPolicy,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub fast: Option<bool>,
    pub compact_percent: Option<u64>,
    pub env: Vec<(String, String)>,
    pub code_mode: Option<CodeMode>,
    pub working_directory: PathBuf,
    pub timeout: Duration,
    pub auth_overlay: ProviderAuthOverlay,
}

pub fn compose_envelope(system: &str, user: &str) -> String {
    let system_len = system.len();
    format!("SYSTEM_LEN={system_len}\nSYSTEM:\n{system}\nEND_SYSTEM\nUSER:\n{user}\nEND_USER\n")
}

pub(super) fn envelope_system(text: &str) -> Option<&str> {
    let (len, body) = text
        .strip_prefix("SYSTEM_LEN=")?
        .split_once("\nSYSTEM:\n")?;
    let (system, tail) = body.split_at_checked(len.parse().ok()?)?;
    tail.starts_with("\nEND_SYSTEM\nUSER:\n").then_some(system)
}

pub fn refresh_guide(guide: &str) -> String {
    format!("아래가 지금의 안내이고 시작할 때 받은 같은 안내를 대신한다.\n{guide}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn request() -> ProviderTurnRequest {
        ProviderTurnRequest {
            provider: crate::domain::provider::ProviderKind::Antigravity,
            prompt: "hello".into(),
            system_prompt: Some("sys".into()),
            tool_policy: ToolPolicy::default(),
            model: None,
            effort: None,
            fast: None,
            compact_percent: None,
            env: Vec::new(),
            code_mode: None,
            working_directory: PathBuf::from("/tmp"),
            timeout: Duration::from_secs(120),
            auth_overlay: crate::services::provider_auth_profile::ProviderAuthOverlay::default_for(
                crate::domain::provider::ProviderKind::Antigravity,
            ),
        }
    }

    #[cfg(unix)]
    #[test]
    fn prepare_launches_an_agy_found_on_a_relative_path_entry_by_absolute_path() {
        use std::os::unix::fs::PermissionsExt;
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let bin = tempfile::TempDir::new().expect("temp dir");
        std::fs::write(bin.path().join("agy"), "#!/bin/sh\necho 'agy 1.0.0'\n").expect("stub");
        std::fs::set_permissions(
            bin.path().join("agy"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
        let cwd = std::env::current_dir().expect("cwd");
        let relative: PathBuf = cwd
            .components()
            .skip(1)
            .map(|_| std::path::Path::new(".."))
            .chain(
                bin.path()
                    .components()
                    .skip(1)
                    .map(|part| part.as_os_str().as_ref()),
            )
            .collect();
        let _path =
            crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(&relative);
        let _override = crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock(
            "AGENTDESK_AGY_PATH",
        );
        unsafe { std::env::remove_var("AGENTDESK_AGY_PATH") };

        let prepared =
            super::super::installed(&request(), 1).expect("agy on a relative PATH entry");
        assert_eq!(prepared.program, cwd.join(&relative).join("agy"));
        assert!(prepared.program.is_absolute());
        assert_eq!(prepared.cwd, PathBuf::from("/tmp"));
    }

    #[cfg(unix)]
    #[test]
    fn localappdata_fallback_runs_the_found_agy_by_absolute_path_from_another_cwd() {
        use std::os::unix::fs::PermissionsExt;
        const CHILD: &str = "ADK_AGY_LOCALAPPDATA_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = tempfile::tempdir().unwrap();
            let binary = root.path().join("local/agy/bin/agy.exe");
            std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
            std::fs::write(&binary, "#!/bin/sh\n: > started\n").unwrap();
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
            let thread = std::thread::current();
            let name = thread.name().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .current_dir(root.path())
                .env(CHILD, "1")
                .env("HOME", root.path())
                .env("AGENTDESK_ROOT_DIR", root.path())
                .env("PATH", root.path())
                .env("LOCALAPPDATA", "local")
                .env_remove("AGENTDESK_AGY_PATH")
                .output()
                .unwrap();
            crate::config::test_instance::test_support::assert_single_test_passed(&output, name);
            return;
        }
        let cwd = std::env::current_dir().unwrap();
        let mut req = request();
        req.working_directory = cwd.join("work");
        std::fs::create_dir_all(&req.working_directory).unwrap();
        let launch = super::super::installed(&req, 1).unwrap();
        assert_eq!(launch.program, cwd.join("local/agy/bin/agy.exe"));
        assert!(
            launch
                .provider_command()
                .unwrap()
                .current_dir(&req.working_directory)
                .status()
                .unwrap()
                .success()
        );
        assert!(req.working_directory.join("started").exists());
    }

    #[test]
    fn agy_launch_trust_is_session_only_and_never_applies_to_claude() {
        use super::super::{Launch, session_files::HOME_KEY};
        use serde_json::{Value, json};
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        let cwd = root.path().join("project.with.dot '한글'");
        std::fs::create_dir(&cwd).unwrap();
        config.agents.push(
            serde_json::from_value(
                json!({"id":"fixture","name":"Agent","channels":{"antigravity":{"workspace":cwd}}}),
            )
            .unwrap(),
        );
        crate::config_live_reload::install(config);
        let dir = root.path().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let original = json!({"model":"kept","trustedWorkspaces":["existing"]}).to_string();
        std::fs::write(&file, &original).unwrap();
        let launch = |cwd: &PathBuf, provider: ProviderKind| {
            let mut cmd = Launch {
                program: "agy".into(),
                resolution: None,
                args: Vec::new(),
                cwd: cwd.clone(),
                env: vec![(HOME_KEY.into(), root.path().display().to_string())],
                unset_env: vec![],
            };
            if provider == ProviderKind::Antigravity {
                cmd.on_screen(None, &(None, None));
            }
            cmd.screen_args(provider.as_str())
        };
        assert!(launch(&cwd, ProviderKind::Claude).is_empty());
        assert!(
            !launch(&dir, ProviderKind::Antigravity)
                .iter()
                .any(|arg| arg == "--settings")
        );
        let args = launch(&cwd, ProviderKind::Antigravity);
        let value = &args
            .windows(2)
            .find(|pair| pair[0] == "--settings")
            .unwrap()[1];
        assert_eq!(
            serde_json::from_str::<Value>(value).unwrap(),
            json!({"trustedWorkspaces":[cwd.canonicalize().unwrap()]})
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }

    #[tokio::test]
    async fn restricted_policy_fails_before_prepare() {
        let mut req = request();
        req.tool_policy =
            ToolPolicy::from_legacy_allowed_tools(&["Read".into(), "Grep".into(), "Glob".into()]);
        let base = std::path::Path::new(crate::runtime_layout::REPO_ROOT).join("target/tmp");
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::tempdir_in(base).unwrap();
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _runtime = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        req.working_directory = root.path().to_owned();
        for provider in [
            ProviderKind::Antigravity,
            ProviderKind::Claude,
            ProviderKind::Codex,
        ] {
            req.auth_overlay = ProviderAuthOverlay::default_for(provider.clone());
            req.provider = provider;
            assert_eq!(
                super::super::installed(&req, 1).unwrap_err(),
                super::super::RESTRICTED_TOOLS
            );
            #[cfg(unix)]
            if req.provider != ProviderKind::Antigravity {
                use crate::services::platform::binary_resolver::{
                    BinaryResolution, probe_provider_login,
                };
                use std::os::unix::fs::PermissionsExt;
                let name = req.provider.as_str();
                let path = root.path().join(name);
                let call = path.with_extension("calls");
                std::fs::write(&path, "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.calls\"\n")
                    .unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                let resolution = BinaryResolution {
                    requested_binary: name.into(),
                    resolved_path: Some(path.display().to_string()),
                    canonical_path: None,
                    source: None,
                    attempts: vec![],
                    failure_kind: None,
                    exec_path: None,
                };
                assert_eq!(probe_provider_login(&resolution).await, Some(true));
                let expected = if req.provider == ProviderKind::Claude {
                    "auth status\n"
                } else {
                    "login status\n"
                };
                assert_eq!(std::fs::read_to_string(call).unwrap(), expected);
            }
        }
        assert!(!root.path().join("ar").exists());
    }
}
