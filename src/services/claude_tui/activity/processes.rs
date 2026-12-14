//! Descendants only veto cleanup; failure and absence never establish idle.
#[cfg(unix)]
use crate::services::{
    process::{self, ProcessIdentity, ProcessIdentityProbe},
    session_host::{HostSessionRef, InteractiveSessionHost, TmuxHost},
};
#[cfg(unix)]
use std::{
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Descendants {
    Present,
    NoneObserved,
    Unknown,
}
pub fn observe(session: &str) -> Descendants {
    let Some((root, text)) = process_table(session) else {
        return Descendants::Unknown;
    };
    ancestry(root, &text)
}
#[cfg(not(unix))]
fn process_table(_: &str) -> Option<(u32, String)> {
    None
}
#[cfg(unix)]
fn process_table(session: &str) -> Option<(u32, String)> {
    let root = TmuxHost
        .execution_pid(HostSessionRef::tmux(session))
        .ok()
        .flatten()?;
    let birth = ProcessIdentity::capture(root);
    let mut command = Command::new("ps");
    command
        .args(["-eo", "pid=,ppid="])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    process::configure_child_process_group(&mut command);
    let output = command.spawn().map_err(|_| ()).and_then(|child| {
        process::wait_with_output_timeout(child, Duration::from_secs(2), "activity ancestry")
            .map_err(|_| ())
    });
    let output = output.ok()?;
    if !output.status.success()
        || output.stdout.len() > 4 * 1024 * 1024
        || birth.probe(root) != ProcessIdentityProbe::Same
        || TmuxHost
            .execution_pid(HostSessionRef::tmux(session))
            .ok()
            .flatten()
            != Some(root)
    {
        return None;
    }
    Some((root, String::from_utf8(output.stdout).ok()?))
}
fn ancestry(root: u32, text: &str) -> Descendants {
    let mut rows = Vec::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 2 {
            return Descendants::Unknown;
        }
        let (Ok(pid), Ok(parent)) = (fields[0].parse::<u32>(), fields[1].parse::<u32>()) else {
            return Descendants::Unknown;
        };
        rows.push((pid, parent));
    }
    if !rows.iter().any(|(pid, _)| *pid == root) {
        return Descendants::Unknown;
    }
    // A verified direct child is already a descendant; no absence grants idle.
    if rows
        .iter()
        .any(|(pid, parent)| *pid != root && *parent == root)
    {
        Descendants::Present
    } else {
        Descendants::NoneObserved
    }
}

#[cfg(unix)]
pub(crate) fn resident_server_command(exec: &std::path::Path, argv: &[String]) -> bool {
    use std::path::Path;

    let Some((arg0, args)) = argv.split_first() else {
        return false;
    };
    let Some(binary) = exec.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !exec.is_absolute() {
        return false;
    }
    let entry_name = Path::new(arg0).file_name().and_then(|name| name.to_str());
    let stdio = args.len() == 1 && args[0] == "--stdio";
    let mcp = |name: &str| {
        matches!(
            name,
            "mcp-server-fetch"
                | "mcp-server-git"
                | "mcp-server-time"
                | "mcp-server-filesystem"
                | "mcp-server-memory"
                | "mcp-server-memento"
                | "memento-mcp"
                | "mcp-server-brave-search"
                | "brave-search-mcp-server"
        )
    };
    match binary {
        "clangd" => {
            entry_name == Some(binary)
                && args.iter().all(|arg| {
                    matches!(
                        arg.as_str(),
                        "--stdio"
                            | "--background-index"
                            | "--clang-tidy"
                            | "--pch-storage=memory"
                            | "--pch-storage=disk"
                            | "--header-insertion=never"
                            | "--header-insertion=iwyu"
                    ) || arg
                        .strip_prefix("-j=")
                        .is_some_and(|count| count.parse::<u16>().is_ok_and(|count| count > 0))
                })
        }
        "rust-analyzer" => entry_name == Some(binary) && (args.is_empty() || stdio),
        "gopls" => {
            entry_name == Some(binary)
                && (args.is_empty() || (args.len() == 1 && args[0] == "serve"))
        }
        "node" => {
            let Some((script, flags)) = args.split_first() else {
                return false;
            };
            let script = Path::new(script);
            entry_name == Some(binary)
                && script.is_absolute()
                && ((flags.len() == 1
                    && flags[0] == "--stdio"
                    && [
                        "node_modules/typescript-language-server/lib/cli.mjs",
                        "node_modules/pyright/dist/pyright-langserver.js",
                    ]
                    .iter()
                    .any(|suffix| script.ends_with(suffix)))
                    || [
                        "node_modules/@modelcontextprotocol/server-filesystem/dist/index.js",
                        "node_modules/@modelcontextprotocol/server-memory/dist/index.js",
                        "node_modules/@modelcontextprotocol/server-brave-search/dist/index.js",
                        "node_modules/@brave/brave-search-mcp-server/dist/index.js",
                        "node_modules/@brave/brave-search-mcp-server/dist/index.cjs",
                    ]
                    .iter()
                    .any(|suffix| script.ends_with(suffix)))
        }
        interpreter
            if matches!(interpreter, "python" | "python3")
                || interpreter
                    .strip_prefix("python3.")
                    .is_some_and(|version| version.parse::<u16>().is_ok()) =>
        {
            entry_name == Some(binary)
                && args.first().is_some_and(|script| {
                    let script = Path::new(script);
                    script.is_absolute()
                        && script
                            .parent()
                            .and_then(|parent| parent.file_name())
                            .is_some_and(|leaf| leaf == "bin")
                        && script
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(mcp)
                })
        }
        "memento" => entry_name == Some(binary) && matches!(args, [sub] if sub == "mcp"),
        _ => entry_name == Some(binary) && mcp(binary),
    }
}
