use super::*;
use std::os::unix::fs::PermissionsExt;

pub struct Rig {
    pub root: crate::config::TestRuntimeRootGuard,
}

impl Default for Rig {
    fn default() -> Self {
        Self::new()
    }
}

impl Rig {
    pub fn new() -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let program = root.path().join("tmux");
        let binary = binary_resolver::runtime_command("tmux").unwrap();
        let binary =
            crate::services::process::shell_escape(&binary.get_program().to_string_lossy());
        let socket = format!("i8119-s1-{}", uuid::Uuid::new_v4().simple());
        std::fs::write(
            &program,
            format!("#!/bin/sh\nexec {binary} -L {socket} -f /dev/null \"$@\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { root }
    }

    pub fn program(&self) -> std::path::PathBuf {
        self.root.path().join("tmux")
    }

    pub fn raw(&self, args: &[&str]) -> Output {
        Command::new(self.program())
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
