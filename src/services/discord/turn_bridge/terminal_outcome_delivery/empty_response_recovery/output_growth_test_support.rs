//! Appends fixture output between the two stale-session scans.

static PENDING: std::sync::LazyLock<dashmap::DashMap<String, String>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

pub(crate) fn after_first_scan(path: &str, line: &str) {
    PENDING.insert(path.to_string(), line.to_string());
}

pub(in crate::services::discord::turn_bridge::terminal_outcome_delivery::empty_response_recovery) fn grow(
    path: &str,
) {
    use std::io::Write as _;
    let Some((_, line)) = PENDING.remove(path) else {
        return;
    };
    let mut file = std::fs::OpenOptions::new().append(true).open(path);
    writeln!(file.as_mut().unwrap(), "{line}").unwrap();
}
