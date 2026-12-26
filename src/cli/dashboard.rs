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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dashboard_opens_only_when_a_local_display_is_available() {
        let url = "http://127.0.0.1:1234";
        for (ssh, display, should_open) in [
            (false, true, true),
            (true, true, false),
            (false, false, false),
            (true, false, false),
        ] {
            let mut called = false;
            open_if_visible(url, ssh, display, |target| {
                assert_eq!(target, url);
                called = true;
                Ok(())
            })
            .unwrap();
            assert_eq!(called, should_open);
        }
    }
}
