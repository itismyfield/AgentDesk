use super::*;
use std::os::unix::fs::PermissionsExt;

pub struct Rig {
    pub dir: tempfile::TempDir,
    _path: crate::config::TestEnvVarGuard,
    _root: crate::config::TestEnvVarGuard,
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Default for Rig {
    fn default() -> Self {
        Self::new()
    }
}

impl Rig {
    pub fn new() -> Self {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("tmux");
        let binary = crate::services::platform::binary_resolver::runtime_command("tmux").unwrap();
        let binary =
            crate::services::process::shell_escape(&binary.get_program().to_string_lossy());
        let socket = format!("i8119-s1-{}", uuid::Uuid::new_v4().simple());
        std::fs::write(
            &program,
            format!("#!/bin/sh\nexec {binary} -L {socket} -f /dev/null \"$@\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            dir.path(),
        );
        let path =
            crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(dir.path());
        Self {
            dir,
            _path: path,
            _root: root,
            _lock: lock,
        }
    }

    pub fn raw(&self, args: &[&str]) -> Output {
        Command::new(self.dir.path().join("tmux"))
            .env_remove("AGENTDESK_IDENTITY")
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.raw(&["kill-server"]);
    }
}

/// Existing scripted panes explicitly carry management evidence at their process boundary.
pub fn managed_fixture_program(program: std::path::PathBuf) -> std::path::PathBuf {
    let program = crate::services::platform::binary_resolver::runtime_command(program)
        .unwrap()
        .get_program()
        .to_owned();
    let program = std::path::PathBuf::from(program);
    let identity =
        crate::services::session_identity_metadata::runtime_identity("scripted-fixture").unwrap();
    let assignment = identity.environment_assignment().unwrap();
    let wrapper = program.with_file_name(format!("marked-tmux-{}", uuid::Uuid::new_v4()));
    let quote = crate::services::process::shell_escape;
    std::fs::write(&wrapper, format!("#!/bin/sh\ncase \"$*\" in *show-environment*AGENTDESK_IDENTITY*) printf '%s\\n' {} ;; *) exec {} \"$@\" ;; esac\n", quote(&assignment), quote(&program.to_string_lossy()))).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

/// Keeps a PATH-first stub's entry path while supplying its managed-session evidence.
pub fn mark_fixture_program(program: std::path::PathBuf) {
    let stub = program.with_file_name(format!("tmux-stub-{}", uuid::Uuid::new_v4()));
    std::fs::rename(&program, &stub).unwrap();
    let wrapper = managed_fixture_program(stub);
    std::fs::rename(wrapper, program).unwrap();
}
