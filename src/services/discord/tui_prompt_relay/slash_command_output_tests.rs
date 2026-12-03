use super::*;

/// One row through the relay's bookkeeping and note, without its display dedupe.
fn note(tmux: &str, kind: &str, raw: &str) -> String {
    let paired = take_output_command(tmux, kind, raw);
    local_slash_control_note(tmux, kind, raw, paired)
}

#[test]
fn multi_line_output_keeps_its_lines_and_cannot_close_the_block() {
    let tmux = "AgentDesk-claude-i8142-slash-lines";
    note(tmux, "/status", "<command-name>/status</command-name>");
    assert_eq!(
        note(
            tmux,
            "local-command-stdout",
            "<local-command-stdout>\nmodel: sonnet\n  effort: low\n@everyone ```\n</local-command-stdout>",
        ),
        crate::domain::message_split::bounded_raw_code_block_notice(
            "-# ⚙️ /status",
            "model: sonnet\n  effort: low\n@everyone ```"
        )
    );
}
