#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

use super::model::HostKind;
#[cfg(unix)]
use super::registry::core_binary;
use super::registry::{EngineInstall, Registered, env_path, install_script, xdg_home, xdg_runtime};

#[cfg(unix)]
mod events;
#[cfg(unix)]
mod host;
#[cfg(unix)]
mod transport;

#[cfg(unix)]
pub use host::HcHost;

pub(super) const ENGINE: Registered = Registered {
    kind: HostKind::HerdrCore,
    default_socket: hc_socket,
    #[cfg(unix)]
    open: |socket| {
        let hc = |at: &Path| core_binary("hc", at);
        Ok(Some(Box::new(HcHost::new(socket.into(), hc))))
    },
    codex_args: &["-c", "tui.animations=false"],
    #[cfg(unix)]
    list_args: &["ls"],
    #[cfg(unix)]
    list_env: Some("HC_SESSION"),
    pane_ids: |id| vec![id],
    attach: Some(|handle| {
        let valid = regex::Regex::new("^t[0-9][0-9bcdfghjkmnpqrstvwxyz]{0,30}$").ok()?;
        (valid.is_match(handle) && crate::utils::redact::redact_known_secrets(handle) == handle)
            .then(|| format!("hc attach {handle}"))
    }),
    #[cfg(unix)]
    target: |cmd, path| cmd.env("HC_SOCKET", path),
    #[cfg(unix)]
    note: "hc는 공개 터미널 엔진이에요. Linux와 macOS에서 명령 한 줄로 설치해요.",
    install: install_script!(
        "https://releases.herdr.dev/core/install.sh",
        "",
        r#"'mktemp() { if [ "$*" = -d ] && [ -n "${TMPDIR:-}" ]; then set -- -d "$TMPDIR/hc.XXXXXX"; fi; command mktemp "$@"; }' "#
    ),
};

fn hc_socket() -> Option<PathBuf> {
    if let Some(socket) = env_path("HC_SOCKET") {
        return Some(socket);
    }
    let config = xdg_home("XDG_CONFIG_HOME", ".config")?.join("herdr-core/config.toml");
    if config.try_exists().ok()? {
        let text = std::fs::read_to_string(config).ok()?;
        let doc = text.parse::<toml_edit::DocumentMut>().ok()?;
        if let Some(socket) = doc.get("socket") {
            return socket.as_str().map(PathBuf::from);
        }
    }
    let session = std::env::var("HC_SESSION").unwrap_or_else(|_| "default".into());
    if session.is_empty() || session.contains('/') || matches!(session.as_str(), "." | "..") {
        return None;
    }
    let dir = xdg_runtime()
        .map(|dir| dir.join("herdr-core"))
        .or_else(|| {
            xdg_home("XDG_STATE_HOME", ".local/state")
                .map(|dir| dir.join("herdr-core").join(&session))
        })?;
    Some(dir.join(format!("{session}.sock")))
}
