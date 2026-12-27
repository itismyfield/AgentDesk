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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn request() -> ProviderTurnRequest {
        ProviderTurnRequest {
            provider: crate::services::provider::ProviderKind::Antigravity,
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
                crate::services::provider::ProviderKind::Antigravity,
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
            let selector = format!(
                "{}::localappdata_fallback_runs_the_found_agy_by_absolute_path_from_another_cwd",
                module_path!().split_once("::").unwrap().1
            );
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &selector, "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            crate::config::test_instance::test_support::assert_single_test_passed(
                &output, &selector,
            );
            return;
        }
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::TempDir::new().expect("temp dir");
        let isolate = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _home = isolate("HOME", root.path());
        let _path = isolate("PATH", root.path());
        let (bin, marker) = (root.path().join("agy/bin"), root.path().join("ran"));
        std::fs::create_dir_all(&bin).expect("bin dir");
        let stub = format!("#!/bin/sh\n: > '{}'\n", marker.display());
        std::fs::write(bin.join("agy.exe"), stub).expect("stub");
        std::fs::set_permissions(bin.join("agy.exe"), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        let cwd = std::env::current_dir().expect("cwd");
        let relative: PathBuf = cwd
            .components()
            .skip(1)
            .map(|_| std::path::Path::new(".."))
            .chain(
                root.path()
                    .components()
                    .skip(1)
                    .map(|part| part.as_os_str().as_ref()),
            )
            .collect();
        let _local = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "LOCALAPPDATA",
            &relative,
        );
        let _override = crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock(
            "AGENTDESK_AGY_PATH",
        );
        unsafe { std::env::remove_var("AGENTDESK_AGY_PATH") };
        let mut req = request();
        req.working_directory = root.path().join("a/b/c/d/e/f/g/h/i/j/k/l/m");
        std::fs::create_dir_all(&req.working_directory).expect("child cwd");

        let prepared = super::super::installed(&req, 1).expect("agy from LOCALAPPDATA");
        assert_eq!(
            prepared.program,
            cwd.join(&relative).join("agy/bin/agy.exe")
        );
        assert!(prepared.program.is_absolute());
        assert!(
            prepared
                .provider_command()
                .unwrap()
                .current_dir(&prepared.cwd)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            marker.exists(),
            "the selected agy must start from the child cwd"
        );
    }

    #[test]
    fn restricted_policy_fails_before_prepare() {
        let mut req = request();
        req.tool_policy =
            ToolPolicy::from_legacy_allowed_tools(&["Read".into(), "Grep".into(), "Glob".into()]);
        assert!(
            super::super::installed(&req, 1)
                .unwrap_err()
                .contains("UnsupportedToolPolicy")
        );
    }
}
