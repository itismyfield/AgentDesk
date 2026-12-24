use super::*;

pub(super) trait TailClock {
    fn sleep(&self, duration: Duration);
}

pub(super) struct SystemTailClock;

impl TailClock for SystemTailClock {
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

pub(super) fn tail_with_clock<L: Into<HostLiveness>>(
    (rollout_path, start_offset, initial_session_id): (&Path, u64, Option<String>),
    sender: &Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    mut is_alive: impl FnMut() -> L,
    mut on_user_message: Option<UserMessageSink>,
    clock: &impl TailClock,
) -> Result<ReadOutputResult, String> {
    let (token, logical) = cancel_token
        .and_then(|token| {
            let logical = crate::services::provider::herdr_provider_terminal_only(Some(&token))?;
            Some((token, logical))
        })
        .ok_or("Codex rollout tail refused: the turn holds no stop state")?;
    let mut file = std::fs::File::open(rollout_path)
        .map_err(|error| format!("open Codex rollout {}: {error}", rollout_path.display()))?;
    let seek_offset = super::super::session::checkpoint::boundary(&mut file, start_offset)
        .map_err(|error| error.to_string())?;
    file.seek(SeekFrom::Start(seek_offset))
        .map_err(|error| format!("seek Codex rollout {}: {error}", rollout_path.display()))?;

    let mut state = RolloutParseState {
        source_file: Some(
            crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(&file),
        ),
        session_id: initial_session_id,
        ..RolloutParseState::default()
    };
    let mut current_offset = seek_offset;
    let mut partial_line = Vec::new();
    let mut buf = [0u8; 8192];
    let turn = (seek_offset, token.turn_nonce(), logical.as_str());
    // The producer suppresses all rollout emissions after cancellation.
    let sender = RelaySuppressionSender::new(sender, Some(&token));
    let accept = parser::RecordAcceptance::new(&token);

    let mut death = ConfirmedDeadPane::default();
    loop {
        if sender.cancel_observed() {
            return Ok(ReadOutputResult::Cancelled {
                offset: current_offset,
            });
        }

        let read = state.terminal_error.is_none().then(|| file.read(&mut buf));
        match read {
            None | Some(Ok(0)) => {
                let mut pane_is_alive =
                    || !death.observe(is_alive().into(), Some((&file, current_offset)));
                if let Some(ended) = parser::herdr_eof(
                    &sender,
                    (&mut state, &mut partial_line),
                    rollout_path,
                    turn,
                    &accept,
                    &mut pane_is_alive,
                    || clock.sleep(Duration::from_millis(100)),
                ) {
                    return Ok(ended);
                }
            }
            Some(Ok(n)) => {
                #[cfg(all(any(test, feature = "test-support"), unix))]
                crate::services::codex::source_io::read(&file, "rollout_tail", n as u64);
                death.reset();
                current_offset += n as u64;
                partial_line.extend_from_slice(&buf[..n]);
                // One read can contain many records; cancellation suppresses every later send.
                while let Some(pos) = partial_line.iter().position(|byte| *byte == b'\n') {
                    // A stop leaves this and later bytes unaccepted in `partial_line`.
                    if accept.accept_next_record(&state) == parser::NextRecord::StopBefore {
                        break;
                    }
                    let line: Vec<u8> = partial_line.drain(..=pos).collect();
                    if line
                        .windows(b"UserMessage".len())
                        .any(|word| word == b"UserMessage")
                        && let Ok(json) = serde_json::from_slice(&line)
                    {
                        let _ = crate::services::codex_tui::busy_inject::observe_native_record(
                            rollout_path,
                            seek_offset + state.bytes_read,
                            &json,
                        );
                        if let Some(observe) = on_user_message.as_mut()
                            && let Some((text, _)) =
                                crate::services::codex_tui::busy_inject::user_input(&json)
                        {
                            observe(&text);
                        }
                    }
                    state.record(line.len());
                    process_rollout_line_bytes(&line, &sender, &mut state);
                }
            }
            Some(Err(error)) => {
                return Err(format!(
                    "read Codex rollout {}: {error}",
                    rollout_path.display()
                ));
            }
        }
    }
}

#[cfg(all(test, unix))]
#[path = "following_source_tests.rs"]
mod tests;
