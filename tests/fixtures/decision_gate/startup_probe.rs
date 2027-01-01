mod config {
    pub mod test_instance {
        pub fn requested() -> bool {
            false
        }
        pub mod environment {
            pub fn runtime_path() -> Result<Option<&'static str>, String> {
                Ok(None)
            }
            pub fn claude_login_enabled_checked() -> Result<bool, String> {
                Ok(false)
            }
            pub fn provider_home(_: &str) -> Result<Option<std::path::PathBuf>, String> {
                Ok(None)
            }
        }
    }
}
mod services {
    #[path = "__ROOT__/src/services/claude_command.rs"]
    pub mod claude_command;
    pub mod process {
        pub fn shell_escape(value: &str) -> String {
            value.to_owned()
        }
    }
    pub mod platform {
        use std::ffi::{OsStr, OsString};
        use std::path::{Path, PathBuf};
        use std::process::Command;
        use std::sync::OnceLock;
        pub struct BinaryResolution {
            pub resolved_path: Option<String>,
        }
        pub fn apply_binary_resolution(_: &mut Command, _: &BinaryResolution) {}
        pub mod binary_resolver {
            pub fn resolve_claude_binary_sealed(
                _: crate::services::claude_command::ClaudeSeal,
            ) -> super::BinaryResolution {
                super::BinaryResolution {
                    resolved_path: std::env::args().nth(1),
                }
            }
        }
        fn merged_runtime_path() -> Option<OsString> {
            None
        }
        fn resolve_login_shell_path_os() -> Option<OsString> {
            None
        }
        fn standard_fallback_dirs() -> Vec<PathBuf> {
            Vec::new()
        }
        fn os_value_is_empty(_: &OsStr) -> bool {
            true
        }
        fn unique_paths(_: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
            Vec::new()
        }
        fn join_paths_lossy(_: Vec<PathBuf>) -> Option<OsString> {
            None
        }
        fn resolve_in_paths(_: &OsStr, _: Option<OsString>, _: &Path) -> Option<PathBuf> {
            None
        }
        fn current_dir_fallback() -> PathBuf {
            PathBuf::from("/")
        }
        #[cfg(target_os = "macos")]
        mod which {
            pub fn which(path: std::path::PathBuf) -> Result<std::path::PathBuf, ()> {
                path.is_file().then_some(path).ok_or(())
            }
        }
        #[path = "__ROOT__/src/services/platform/binary_resolver/runtime_path.rs"]
        pub mod runtime_path;
    }
}
#[path = "__ROOT__/src/services/decision_gate/runtime/key_initial_env.rs"]
mod initial_env;

fn main() {
    let [key, fallback] = unsafe { initial_env::take() };
    assert_eq!(key.as_deref(), Some("fixture-probe-sentinel"));
    assert_eq!(fallback.as_deref(), Some("fixture-fallback-sentinel"));
    let stub = std::env::args().nth(1).unwrap();
    let (claude, resolution) = services::claude_command::ClaudeBinary::resolve().unwrap();
    for mut command in [
        services::platform::runtime_path::runtime_command(&stub).unwrap(),
        services::claude_command::ClaudeCommandBuilder::for_agents(&claude, &resolution)
            .into_command()
            .unwrap(),
    ] {
        let output = command.output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"unset:unset", "child inherited credential");
    }
    println!("captured=true children=2 inherited=0");
}
