#![cfg(unix)]

use std::sync::Arc;

use super::super::ProviderKind;
use super::*;
use crate::services::provider::cancel_token_cleanup::authority::TmuxBinding;
use crate::services::session_host;

#[derive(Clone, Copy, Debug)]
pub enum Mark {
    Absent,
    Hosted,
    Process,
    Zellij,
    Unreadable,
}

pub const NOT_TMUX: [Mark; 4] = [Mark::Hosted, Mark::Process, Mark::Zellij, Mark::Unreadable];

pub fn stop_cases() -> impl Iterator<Item = (Mark, bool)> {
    NOT_TMUX
        .into_iter()
        .chain([Mark::Absent])
        .flat_map(|host| [(host, true), (host, false)])
}

pub fn mark(name: &str, mark: Mark) {
    let path = session_host::session_temp_path(name, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&path).parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir(&path);
    match mark {
        Mark::Absent => {}
        Mark::Hosted => std::fs::write(&path, "herdr_core").unwrap(),
        Mark::Process => std::fs::write(&path, "process").unwrap(),
        Mark::Zellij => std::fs::write(&path, "zellij").unwrap(),
        Mark::Unreadable => std::fs::create_dir(&path).unwrap(),
    }
}

pub struct Fixture {
    codex: std::process::Child,
    _root: crate::config::TestRuntimeRootGuard,
}

impl Fixture {
    pub fn new() -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let codex_path = root.path().join("codex");
        std::os::unix::fs::symlink("/bin/sleep", &codex_path).unwrap();
        let codex = std::process::Command::new(&codex_path)
            .arg("600")
            .spawn()
            .expect("codex stand-in");
        let listed = || {
            let ps = std::process::Command::new("ps")
                .args(["-p", &codex.id().to_string(), "-o", "command="])
                .output();
            ps.is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("codex"))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !listed() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Self { codex, _root: root }
    }

    pub fn pid(&self) -> u32 {
        self.codex.id()
    }

    pub fn child_running(&mut self) -> bool {
        self.codex.try_wait().expect("poll fixture child").is_none()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.codex.kill();
        let _ = self.codex.wait();
    }
}

pub fn run<F: std::future::Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(future)
}

pub fn bound_token(provider: &ProviderKind, name: &str) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    if matches!(provider, ProviderKind::Claude) {
        token.bind_claude_tmux_session(name);
    } else {
        *token.tmux_binding.lock().unwrap() = Some(TmuxBinding::NameOnly {
            name: name.to_string(),
        });
    }
    token
}
