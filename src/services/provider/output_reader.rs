//! Shared output-file polling for provider streams.

use super::{
    CancelToken, ReadOutputResult, ReadyForInputIdleState, ReadyForInputIdleTracker,
    cancel_requested,
};
use crate::services::session_backend::ReadOutputFailure;

/// Under settlement a Herdr turn's reader ends only on its provider's own terminal record; the
/// pane's logical name identifies its frames. Settlement is read first, so production reads nothing.
pub fn herdr_provider_terminal_only(token: Option<&CancelToken>) -> Option<String> {
    if let Some(logical) = crate::services::tui_o::exact_submission::logical_key() {
        return Some(logical);
    }
    use super::cancel_token_claude_interrupt::herdr_stop_settlement_available;
    if !herdr_stop_settlement_available() {
        return None;
    }
    Some(token?.herdr_interrupt_state()?.owner.logical_key.clone())
}

pub fn fold_read_output_result<T>(
    read_result: ReadOutputResult,
    on_ready: impl FnOnce(u64) -> T,
    on_session_died: impl FnOnce(u64) -> T,
) -> T {
    match read_result {
        ReadOutputResult::Completed { offset } | ReadOutputResult::Cancelled { offset } => {
            on_ready(offset)
        }
        ReadOutputResult::SessionDied { offset } => on_session_died(offset),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn poll_output_file_until_result<
    State,
    IsAlive,
    IsReady,
    EmitOffset,
    ProcessLine,
    HasFinal,
    EmitSyntheticDone,
    EmitDeferredError,
    OpenedFile,
>(
    output_path: &str,
    start_offset: u64,
    cancel_token: Option<std::sync::Arc<CancelToken>>,
    state: &mut State,
    is_alive: IsAlive,
    is_ready_for_input: IsReady,
    emit_output_offset: EmitOffset,
    process_line: ProcessLine,
    has_final: HasFinal,
    emit_synthetic_done: EmitSyntheticDone,
    emit_deferred_error: EmitDeferredError,
    opened_file: OpenedFile,
) -> Result<ReadOutputResult, ReadOutputFailure>
where
    IsAlive: FnMut() -> bool,
    IsReady: FnMut() -> bool,
    EmitOffset: FnMut(u64),
    ProcessLine: FnMut(&str, &mut State) -> bool,
    HasFinal: Fn(&State) -> bool,
    EmitSyntheticDone: FnMut(&State) -> bool,
    EmitDeferredError: FnMut(&State),
    OpenedFile: FnOnce(&std::fs::File),
{
    poll_output_file_with_check(
        output_path,
        start_offset,
        cancel_token,
        state,
        OutputCallbacks {
            is_alive,
            is_ready_for_input,
            emit_output_offset,
            process_line,
            has_final,
            emit_synthetic_done,
            emit_deferred_error,
            opened_file,
        },
        |path, offset| {
            #[cfg(any(test, feature = "test-support"))]
            super::read_fault::check(path, offset)?;
            default_read_check(path, offset)
        },
    )
}

pub(super) fn default_read_check(_: &str, _: u64) -> std::io::Result<()> {
    Ok(())
}

pub(super) struct OutputCallbacks<Alive, Ready, Offset, Line, Final, Done, Error, Opened> {
    pub(super) is_alive: Alive,
    pub(super) is_ready_for_input: Ready,
    pub(super) emit_output_offset: Offset,
    pub(super) process_line: Line,
    pub(super) has_final: Final,
    pub(super) emit_synthetic_done: Done,
    pub(super) emit_deferred_error: Error,
    pub(super) opened_file: Opened,
}

pub(super) fn poll_output_file_with_check<
    State,
    Alive,
    Ready,
    Offset,
    Line,
    Final,
    Done,
    Error,
    Opened,
>(
    output_path: &str,
    start_offset: u64,
    cancel_token: Option<std::sync::Arc<CancelToken>>,
    state: &mut State,
    callbacks: OutputCallbacks<Alive, Ready, Offset, Line, Final, Done, Error, Opened>,
    mut before_read: impl FnMut(&str, u64) -> std::io::Result<()>,
) -> Result<ReadOutputResult, ReadOutputFailure>
where
    Alive: FnMut() -> bool,
    Ready: FnMut() -> bool,
    Offset: FnMut(u64),
    Line: FnMut(&str, &mut State) -> bool,
    Final: Fn(&State) -> bool,
    Done: FnMut(&State) -> bool,
    Error: FnMut(&State),
    Opened: FnOnce(&std::fs::File),
{
    use std::io::{Read, Seek, SeekFrom};
    use std::time::{Duration, Instant};

    let OutputCallbacks {
        mut is_alive,
        mut is_ready_for_input,
        mut emit_output_offset,
        mut process_line,
        has_final,
        mut emit_synthetic_done,
        mut emit_deferred_error,
        opened_file,
    } = callbacks;

    let tap =
        crate::services::discord::replay_policy::live::RawTap::for_file(cancel_token.as_deref());
    let wait_start = Instant::now();
    let mut wait_interval = Duration::from_millis(10);
    let max_wait_interval = Duration::from_millis(500);
    loop {
        if std::fs::metadata(output_path).is_ok() {
            break;
        }
        if !is_alive() {
            return Ok(ReadOutputResult::SessionDied {
                offset: start_offset,
            });
        }
        if wait_start.elapsed() > Duration::from_secs(30) {
            return Err(ReadOutputFailure::new(
                "Timeout waiting for output file",
                start_offset,
                false,
            ));
        }
        if cancel_requested(cancel_token.as_deref()) {
            return Ok(ReadOutputResult::Cancelled {
                offset: start_offset,
            });
        }
        std::thread::sleep(wait_interval);
        wait_interval = std::cmp::min(
            Duration::from_millis((wait_interval.as_millis() as f64 * 1.5) as u64),
            max_wait_interval,
        );
    }

    if start_offset > 0 {
        emit_output_offset(start_offset);
    }

    let mut file = std::fs::File::open(output_path).map_err(|e| {
        ReadOutputFailure::new(
            format!("Failed to open output file: {e}"),
            start_offset,
            false,
        )
    })?;
    opened_file(&file);
    file.seek(SeekFrom::Start(start_offset)).map_err(|e| {
        ReadOutputFailure::new(
            format!("Failed to seek output file: {e}"),
            start_offset,
            false,
        )
    })?;

    let mut current_offset = start_offset;
    let mut committed_offset = start_offset;
    let mut partial_line = Vec::new();
    let mut buf = [0u8; 8192];
    let mut no_data_count: u32 = 0;
    let mut ready_for_input_tracker = ReadyForInputIdleTracker::default();

    loop {
        if cancel_requested(cancel_token.as_deref()) {
            return Ok(ReadOutputResult::Cancelled {
                offset: committed_offset,
            });
        }

        let read_result =
            before_read(output_path, current_offset).and_then(|()| file.read(&mut buf));
        match read_result {
            Ok(0) => {
                if crate::services::tmux_common::rotation_target_was_swapped(
                    &file,
                    std::path::Path::new(output_path),
                )
                .map_err(|error| {
                    ReadOutputFailure::new(
                        format!("Failed to verify output file identity: {error}"),
                        committed_offset,
                        true,
                    )
                })? {
                    return Err(ReadOutputFailure::new(
                        "Output file rotated before a terminal result",
                        committed_offset,
                        true,
                    ));
                }
                no_data_count += 1;
                if no_data_count % 25 == 0 {
                    let alive = is_alive();
                    // Growth belongs to the descriptor being read, never a replacement path.
                    let file_len = file
                        .metadata()
                        .map(|meta| meta.len())
                        .unwrap_or(current_offset);
                    if !alive {
                        if file_len > current_offset {
                            continue;
                        }
                        break;
                    }

                    let has_new_bytes = file_len > current_offset;
                    let output_ever_grew = current_offset > start_offset;
                    if !has_new_bytes
                        && ready_for_input_tracker.observe_idle_state(
                            output_ever_grew,
                            is_ready_for_input(),
                            true,
                            Instant::now(),
                        ) == ReadyForInputIdleState::PostWorkIdleTimeout
                    {
                        if !emit_synthetic_done(state) {
                            return Ok(ReadOutputResult::Cancelled {
                                offset: committed_offset,
                            });
                        }
                        return Ok(ReadOutputResult::Completed {
                            offset: committed_offset,
                        });
                    } else if has_new_bytes {
                        ready_for_input_tracker.record_output();
                    }
                }

                let read_interval = if no_data_count < 5 {
                    Duration::from_millis(10)
                } else if no_data_count < 20 {
                    Duration::from_millis(50)
                } else {
                    Duration::from_millis(200)
                };
                std::thread::sleep(read_interval);
            }
            Ok(n) => {
                no_data_count = 0;
                ready_for_input_tracker.record_output();
                current_offset += n as u64;
                partial_line.extend_from_slice(&buf[..n]);
                if let Some(pos) = partial_line.iter().rposition(|byte| *byte == b'\n') {
                    emit_output_offset(committed_offset.saturating_add((pos + 1) as u64));
                }

                while let Some(pos) = partial_line.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = partial_line.drain(..=pos).collect();
                    committed_offset = committed_offset.saturating_add(line.len() as u64);
                    let line = String::from_utf8_lossy(&line);
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }

                    tap.file_activity();
                    if !process_line(trimmed, state) {
                        return Ok(ReadOutputResult::Cancelled {
                            offset: committed_offset,
                        });
                    }

                    if has_final(state) {
                        return Ok(ReadOutputResult::Completed {
                            offset: committed_offset,
                        });
                    }
                }
            }
            Err(_) => break,
        }
    }

    emit_deferred_error(state);
    Ok(ReadOutputResult::SessionDied {
        offset: committed_offset,
    })
}
