use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

pub(super) fn run(
    socket: Option<PathBuf>,
    home: Option<OsString>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let home = home.map(PathBuf::from);
    let socket = match socket {
        Some(socket) => socket,
        None => home
            .clone()
            .ok_or("HOME is unset; pass --socket")?
            .join(".config/herdr/herdr.sock"),
    };
    if !socket.is_absolute() {
        return Err(format!(
            "herdr probe: socket {} is not absolute",
            socket.display()
        ));
    }
    super::super::direct::run_async(async move {
        let env = crate::services::session_host::autostart::Environment::for_home(home);
        let report =
            crate::services::session_host::policy::diagnostics::probe(&socket, env).await?;
        let text = serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string());
        writeln!(out, "{text}").map_err(|error| format!("herdr probe output: {error}"))
    })
}

#[cfg(test)]
#[path = "herdr_probe_tests.rs"]
mod tests;
