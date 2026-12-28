use std::path::PathBuf;

use super::model::HostKind;
#[cfg(unix)]
use super::registry::core_binary;
use super::registry::{EngineInstall, Registered, env_path, install_script, xdg_home, xdg_runtime};

#[cfg(unix)]
mod cli;
#[cfg(unix)]
mod events;
#[cfg(unix)]
mod host;

#[cfg(unix)]
pub use host::RexHost;

const REX_INSTALL: EngineInstall = if cfg!(target_os = "macos") {
    EngineInstall::Open("https://www.superlogical.com/rex/download")
} else {
    install_script!(
        "https://pkgs.superlogical.com/rex/install.sh",
        " -s -- --user"
    )
};

pub(super) const ENGINE: Registered = Registered {
    kind: HostKind::Rex,
    default_socket: rex_socket,
    #[cfg(unix)]
    open: |socket| {
        let binary = core_binary("rex", socket).ok_or("rex is not installed on this node")?;
        Ok(Some(Box::new(RexHost::new(binary, socket.into()))))
    },
    codex_args: &[],
    #[cfg(unix)]
    list_args: &["--autostart=false", "ls"],
    #[cfg(unix)]
    list_env: None,
    pane_ids: |id| id.splitn(2, '|').collect(),
    attach: None,
    #[cfg(unix)]
    target: |cmd, path| cmd.args(["-S", &format!("unix://{}", path.display())]),
    #[cfg(unix)]
    note: "Superlogical의 터미널이에요. Linux는 서버만, macOS는 앱으로 설치해요.",
    install: REX_INSTALL,
};

fn rex_socket() -> Option<PathBuf> {
    if let Some(server) = env_path("REX_SERVER") {
        if server.is_absolute() {
            return Some(server);
        }
        let path = server.to_str()?.strip_prefix("unix://")?;
        let url = url::Url::parse(&format!("file://{path}")).ok()?;
        return url.to_file_path().ok();
    }
    let fallback = || {
        if cfg!(target_os = "macos") {
            dirs::data_dir().map(|dir| dir.join("rex"))
        } else {
            xdg_home("XDG_STATE_HOME", ".local/state").map(|dir| dir.join("rex/run"))
        }
    };
    let dir = env_path("REX_RUNTIME_DIR")
        .or_else(|| xdg_runtime().map(|dir| dir.join("rex")))
        .or_else(fallback)?;
    Some(dir.join("server.sock"))
}
