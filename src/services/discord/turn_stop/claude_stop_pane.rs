use crate::services::tmux_common as screen;

pub fn veto(pane: &str) -> bool {
    screen::tmux_capture_indicates_claude_tui_interactive_modal(pane)
}

fn chrome_rows(pane: &str) -> Vec<&str> {
    let rows: Vec<&str> = pane.lines().filter(|row| !row.trim().is_empty()).collect();
    let skip = rows
        .len()
        .saturating_sub(screen::CLAUDE_TUI_READINESS_SCAN_LINES);
    let recent = &rows[skip..];
    let edge = |row: &str| !row.starts_with(char::is_whitespace);
    let border = |row: &&str| edge(row) && row.trim_end().chars().all(|ch| ch == '─');
    let composer = recent.iter().rposition(|row| row.starts_with('❯'));
    let below = |at: usize| Some(at + recent[at..].iter().position(border)?);
    let status = composer.and_then(below).unwrap_or(recent.len());
    let rows = recent.iter().enumerate();
    let chrome = rows.filter(|(at, row)| *at > status || edge(row));
    chrome.map(|(_, row)| *row).collect()
}

pub fn legacy_evidence(pane: &str) -> (bool, bool) {
    let rows = chrome_rows(pane);
    let spinner = screen::tmux_capture_indicates_claude_tui_structured_spinner(&rows.join("\n"));
    let offered = screen::tmux_recent_lines_show_claude_tui_interrupt_chrome(&rows);
    let active = (screen::tmux_capture_indicates_claude_tui_actively_streaming(pane)
        && (spinner || offered))
        || (spinner && screen::tmux_capture_indicates_claude_tui_prompt_marker(pane));
    (
        screen::tmux_capture_indicates_claude_tui_ready_for_input(pane),
        active,
    )
}
