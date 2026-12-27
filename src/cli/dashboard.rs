use std::process::Command;

fn open_if_visible(
    url: &str,
    ssh: bool,
    display: bool,
    open: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    if !ssh && display {
        open(url)?;
    }
    Ok(())
}

fn nonempty_env(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

pub(super) fn run() -> Result<(), String> {
    let url = crate::config::runtime_config().server.local_base_url();
    println!("{url}");
    let ssh = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .into_iter()
        .any(nonempty_env);
    if ssh {
        return Ok(());
    }
    let display = if cfg!(target_os = "macos") {
        Command::new("launchctl")
            .arg("managername")
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout.starts_with(b"Aqua"))
    } else if cfg!(target_os = "windows") {
        std::env::var("SESSIONNAME")
            .is_ok_and(|name| !name.is_empty() && !name.eq_ignore_ascii_case("Services"))
    } else {
        nonempty_env("DISPLAY") || nonempty_env("WAYLAND_DISPLAY")
    };
    open_if_visible(&url, ssh, display, |url| {
        let mut command = if cfg!(target_os = "macos") {
            Command::new("open")
        } else if cfg!(target_os = "windows") {
            let mut command = Command::new("rundll32");
            command.arg("url.dll,FileProtocolHandler");
            command
        } else {
            Command::new("xdg-open")
        };
        command
            .arg(url)
            .status()
            .map_err(|e| e.to_string())?
            .success()
            .then_some(())
            .ok_or_else(|| "Could not open the default browser".into())
    })
}
