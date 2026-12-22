use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use serde_json::Value;
use toml_edit::{DocumentMut, Item};

pub(crate) struct StdioCommand {
    command: String,
    args: Vec<String>,
}

fn profile_text(path: &Path, uid: u32) -> Option<String> {
    const LIMIT: u64 = 2 * 1024 * 1024;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.mode() & 0o022 != 0
        || metadata.len() > LIMIT
    {
        return None;
    }
    let mut text = String::new();
    (&mut file).take(LIMIT + 1).read_to_string(&mut text).ok()?;
    let state = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    let bound = state(&metadata);
    (text.len() as u64 == metadata.len()
        && state(&file.metadata().ok()?) == bound
        && state(&std::fs::symlink_metadata(path).ok()?) == bound)
        .then_some(text)
}

pub(crate) fn profile_stdio_commands(
    provider: &str,
    source_root: Option<&Path>,
) -> Vec<StdioCommand> {
    let Some(root) = source_root.filter(|path| path.is_absolute()) else {
        return Vec::new();
    };
    let Some(home) = root.parent() else {
        return Vec::new();
    };
    let Some(uid) = std::fs::metadata(home)
        .ok()
        .filter(|meta| meta.is_dir() && meta.mode() & 0o022 == 0)
        .map(|meta| meta.uid())
    else {
        return Vec::new();
    };
    match (provider, root.file_name().and_then(|name| name.to_str())) {
        ("codex", Some("sessions")) => profile_text(&home.join("config.toml"), uid)
            .map_or_else(Vec::new, |text| codex_stdio(&text)),
        ("claude", Some("projects")) => {
            let global = if home.file_name().is_some_and(|name| name == ".claude") {
                home.parent().unwrap_or(home)
            } else {
                home
            };
            let explicit = home.join(".mcp.json");
            let path = match std::fs::symlink_metadata(&explicit) {
                Ok(_) => explicit,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    global.join(".claude.json")
                }
                Err(_) => return Vec::new(),
            };
            profile_text(&path, uid).map_or_else(Vec::new, |text| claude_stdio(&text))
        }
        _ => Vec::new(),
    }
}

fn claude_stdio(text: &str) -> Vec<StdioCommand> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let projects = value["projects"].as_object().into_iter();
    projects
        .flat_map(|projects| projects.values())
        .chain([&value])
        .filter_map(|scope| scope["mcpServers"].as_object())
        .flat_map(|servers| servers.values())
        .filter_map(|server| {
            if (!server["type"].is_null() && server["type"] != "stdio")
                || server["disabled"] == true
                || server["enabled"] == false
            {
                return None;
            }
            let args = if server["args"].is_null() {
                Vec::new()
            } else {
                server["args"]
                    .as_array()?
                    .iter()
                    .map(|arg| arg.as_str().map(str::to_owned))
                    .collect::<Option<_>>()?
            };
            Some(StdioCommand {
                command: server["command"].as_str()?.to_owned(),
                args,
            })
        })
        .collect()
}

fn codex_stdio(text: &str) -> Vec<StdioCommand> {
    let Ok(value) = text.parse::<DocumentMut>() else {
        return Vec::new();
    };
    value
        .get("mcp_servers")
        .and_then(Item::as_table_like)
        .into_iter()
        .flat_map(|servers| servers.iter())
        .filter_map(|(_, server)| {
            let server = server.as_table_like()?;
            if server.get("enabled").and_then(Item::as_bool) == Some(false) {
                return None;
            }
            let args = match server.get("args") {
                Some(args) => args
                    .as_array()?
                    .iter()
                    .map(|arg| arg.as_str().map(str::to_owned))
                    .collect::<Option<_>>()?,
                None => Vec::new(),
            };
            Some(StdioCommand {
                command: server.get("command")?.as_str()?.to_owned(),
                args,
            })
        })
        .collect()
}

fn executable_path(command: &str, search_path: Option<&str>) -> Option<PathBuf> {
    let command = Path::new(command);
    let resolve = |path: &Path| {
        let path = std::fs::canonicalize(path).ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        (meta.is_file() && meta.mode() & 0o111 != 0).then_some(path)
    };
    if command.is_absolute() {
        resolve(command)
    } else if command.file_name() == Some(command.as_os_str()) {
        std::env::split_paths(search_path?)
            .filter(|dir| dir.is_absolute())
            .find_map(|dir| resolve(&dir.join(command)))
    } else {
        None
    }
}

impl StdioCommand {
    pub(crate) fn matches(&self, exec: &Path, argv: &[String], search_path: Option<&str>) -> bool {
        let Some((arg0, args)) = argv.split_first() else {
            return false;
        };
        let Some(binary) = exec.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        let unsafe_entry = |name: &str| {
            matches!(
                name,
                "sh" | "bash"
                    | "dash"
                    | "zsh"
                    | "fish"
                    | "ksh"
                    | "csh"
                    | "tcsh"
                    | "nu"
                    | "cargo"
                    | "rg"
                    | "env"
                    | "sudo"
                    | "npm"
                    | "npx"
                    | "uv"
                    | "uvx"
                    | "bunx"
            )
        };
        if unsafe_entry(binary)
            || [self.command.as_str(), arg0.as_str()].iter().any(|arg| {
                Path::new(arg)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(unsafe_entry)
            })
        {
            return false;
        }
        let Some(program) = executable_path(&self.command, search_path) else {
            return false;
        };
        if !exec.is_absolute() {
            return false;
        }
        let Ok(exec) = std::fs::canonicalize(exec) else {
            return false;
        };
        let interpreter = matches!(binary, "node" | "bun" | "deno" | "ruby" | "perl" | "php")
            || binary.eq_ignore_ascii_case("python")
            || binary.starts_with("python3")
            || binary.starts_with("pypy");
        if exec == program {
            let script =
                !interpreter || args.first().is_some_and(|arg| Path::new(arg).is_absolute());
            return script
                && args == self.args.as_slice()
                && (arg0 == &self.command
                    || executable_path(arg0, search_path).as_deref() == Some(exec.as_path()));
        }
        interpreter
            && args.split_first().is_some_and(|(file, rest)| {
                Path::new(file).is_absolute()
                    && executable_path(file, None).as_ref() == Some(&program)
                    && rest == self.args.as_slice()
            })
    }
}
