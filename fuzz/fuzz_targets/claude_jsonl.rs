#![no_main]

use std::io::{self, Write};

use adk_runtime::services::tui_turn_state::observe_claude_jsonl_turn_state;
use libfuzzer_sys::fuzz_target;
use tempfile::NamedTempFile;

const USER: &[u8] = br#"{"type":"user","message":{"content":"synthetic input"}}"#;
const ASSISTANT: &[u8] =
    br#"{"type":"assistant","message":{"content":[{"type":"text","text":"synthetic output"}]}}"#;
const RESULT: &[u8] = br#"{"type":"result","result":"done","session_id":"synthetic"}"#;

fn exercise(input: &[u8]) -> io::Result<()> {
    let (&shape, data) = input.split_first().unwrap_or((&0, &[]));
    let pieces: &[&[u8]] = match shape % 4 {
        0 => &[input],
        1 => &[USER, b"\n", ASSISTANT, b"\n", RESULT, b"\n", data, b"\n"],
        2 => &[
            USER,
            b"\n",
            ASSISTANT,
            b"\n",
            &RESULT[..RESULT.len() - 1],
            data,
        ],
        _ => &[
            USER, b"\n", ASSISTANT, b"\n", ASSISTANT, b"\n", data, b"\n", RESULT, b"\n",
        ],
    };
    let mut transcript = NamedTempFile::new()?;
    transcript.write_all(&pieces.concat())?;
    std::hint::black_box(observe_claude_jsonl_turn_state(transcript.path()));
    Ok(())
}

fuzz_target!(
    init: {
        if std::env::var_os("AGENTDESK_TEST_RUNTIME").is_none()
            || std::env::var_os("AGENTDESK_ROOT_DIR").is_some()
            || adk_runtime::config::runtime_root().is_none()
        {
            eprintln!("Set AGENTDESK_TEST_RUNTIME, unset AGENTDESK_ROOT_DIR and use an isolated temporary directory");
            std::process::exit(78);
        }
    },
    |input: &[u8]| {
        if let Err(error) = exercise(input) {
            eprintln!("temporary transcript: {error}");
            std::process::exit(74);
        }
    }
);
