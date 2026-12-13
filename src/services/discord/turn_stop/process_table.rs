use super::*;

#[cfg(any(test, feature = "test-support"))]
static SIGINT_TEST_EVENTS: std::sync::LazyLock<std::sync::Mutex<Vec<u32>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

#[cfg(any(test, all(feature = "test-support", unix)))]
pub(super) fn take_sigint_test_events() -> Vec<u32> {
    let mut events = SIGINT_TEST_EVENTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    std::mem::take(&mut *events)
}

#[cfg(unix)]
#[derive(Debug, Clone, Eq, PartialEq)]
struct ProcessRow {
    pid: u32,
    ppid: u32,
    command: String,
}

#[cfg(unix)]
pub(super) fn provider_cli_pid_in_tmux(
    tmux_session_name: &str,
    provider: &ProviderKind,
    tracked_child_pid: Option<u32>,
) -> Option<u32> {
    let pane_pid = crate::services::platform::tmux::pane_pid(tmux_session_name)?;
    let rows = process_table();
    select_provider_pid_in_pane(pane_pid, &rows, provider, tracked_child_pid)
}

#[cfg(unix)]
fn select_provider_pid_in_pane(
    pane_pid: u32,
    rows: &[ProcessRow],
    provider: &ProviderKind,
    tracked_child_pid: Option<u32>,
) -> Option<u32> {
    if let Some(pane_row) = rows.iter().find(|row| row.pid == pane_pid)
        && !command_is_agentdesk_provider_wrapper(&pane_row.command)
        && command_matches_provider(&pane_row.command, provider)
    {
        return Some(pane_pid);
    }

    let descendants = descendant_processes(pane_pid, rows);

    if let Some(pid) = tracked_child_pid
        && descendants.iter().any(|row| {
            row.pid == pid
                && !command_is_agentdesk_provider_wrapper(&row.command)
                && command_matches_provider(&row.command, provider)
        })
    {
        return Some(pid);
    }

    descendants
        .into_iter()
        .filter(|row| !command_is_agentdesk_provider_wrapper(&row.command))
        .filter(|row| command_matches_provider(&row.command, provider))
        .max_by_key(|row| provider_command_match_score(&row.command, provider))
        .map(|row| row.pid)
}

#[cfg(not(unix))]
pub(super) fn provider_cli_pid_in_tmux(
    _tmux_session_name: &str,
    _provider: &ProviderKind,
    _tracked_child_pid: Option<u32>,
) -> Option<u32> {
    None
}

#[cfg(unix)]
fn process_table() -> Vec<ProcessRow> {
    let output = match std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return Vec::new(),
    };

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(parse_process_row)
        .collect()
}

#[cfg(unix)]
fn parse_process_row(line: &str) -> Option<ProcessRow> {
    let mut parts = line.split_whitespace();
    let pid = parts.next()?.parse::<u32>().ok()?;
    let ppid = parts.next()?.parse::<u32>().ok()?;
    let command = parts.collect::<Vec<_>>().join(" ");
    if command.is_empty() {
        return None;
    }
    Some(ProcessRow { pid, ppid, command })
}

#[cfg(unix)]
fn descendant_processes(root_pid: u32, rows: &[ProcessRow]) -> Vec<ProcessRow> {
    let mut descendants = Vec::new();
    let mut stack = vec![root_pid];
    while let Some(parent) = stack.pop() {
        for row in rows.iter().filter(|row| row.ppid == parent) {
            descendants.push(row.clone());
            stack.push(row.pid);
        }
    }
    descendants
}

#[cfg(unix)]
fn command_matches_provider(command: &str, provider: &ProviderKind) -> bool {
    provider_command_match_score(command, provider) > 0
}

#[cfg(unix)]
fn provider_command_match_score(command: &str, provider: &ProviderKind) -> u8 {
    let Some(binary) = provider_cli_binary_name(provider) else {
        return 0;
    };
    let lower = command.to_ascii_lowercase();
    let first = lower
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|ch| ch == '\'' || ch == '"');
    let first_basename = std::path::Path::new(first)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(first);

    if first_basename == binary {
        return 3;
    }
    if lower.contains(&format!("/{binary} "))
        || lower.ends_with(&format!("/{binary}"))
        || lower.contains(&format!(" {binary} "))
    {
        return 2;
    }
    if lower.contains(binary) { 1 } else { 0 }
}

#[cfg(unix)]
fn command_is_agentdesk_provider_wrapper(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    lower.contains(" codex-tmux-wrapper") || lower.contains(" tmux-wrapper")
}

#[cfg(unix)]
fn provider_cli_binary_name(provider: &ProviderKind) -> Option<&'static str> {
    match provider {
        ProviderKind::Claude => Some("claude"),
        ProviderKind::Codex => Some("codex"),
        ProviderKind::Antigravity | ProviderKind::Unsupported(_) => None,
    }
}

#[cfg(unix)]
mod signal {
    pub(in super::super) fn send_sigint(pid: u32) -> Result<(), String> {
        #[allow(unsafe_code)]
        let result = unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().to_string())
        }
    }
}

#[cfg(all(unix, not(any(test, feature = "test-support"))))]
pub(super) use signal::send_sigint;

#[cfg(all(unix, any(test, feature = "test-support")))]
thread_local! {
    static REAL_SIGINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn with_real_sigint<T>(test: impl FnOnce() -> T) -> T {
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            REAL_SIGINT.with(|real| real.set(false));
        }
    }
    REAL_SIGINT.with(|real| real.set(true));
    let _restore = Restore;
    test()
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub(super) fn send_sigint(pid: u32) -> Result<(), String> {
    SIGINT_TEST_EVENTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(pid);
    if REAL_SIGINT.with(std::cell::Cell::get) {
        return signal::send_sigint(pid);
    }
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn send_sigint(_pid: u32) -> Result<(), String> {
    Err("SIGINT fallback is only supported on Unix".to_string())
}
