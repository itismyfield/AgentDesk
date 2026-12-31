use super::*;

pub(super) const NO_SETTLEMENT_STATE: &str =
    "hosted turn: the turn has no settlement state, so its answer is not read";

pub(super) fn read_to_provider_terminal(
    transcript: &str,
    start: u64,
    sender: &Sender<StreamMessage>,
    token: &Arc<CancelToken>,
    ended: impl Fn((u64, SourceFileIdentity)) -> Option<String>,
) -> Result<Option<ClaudeTurnTerminal>, String> {
    let state = token.hosted_interrupt_state().ok_or(NO_SETTLEMENT_STATE)?;
    let Some(start) = start_offset::wait(transcript, start, token, &ended)? else {
        return Ok(None);
    };
    let mut lines = HostedTurnLines::default();
    let opened = std::cell::Cell::new(SourceFileIdentity::Unavailable);
    let tail = std::cell::RefCell::new(None);
    let pending = std::cell::Cell::new(None::<u64>);
    let unanswered = std::cell::Cell::new(false);
    let (offsets, relay) = (sender.clone(), sender.clone());
    let (local, local_rx) = std::sync::mpsc::channel();
    let mut progress = 0;
    let mut process = |line: &str, lines: &mut HostedTurnLines| {
        progress += 1;
        let processed = lines.process_live(line, &local, &state, progress);
        for message in local_rx.try_iter() {
            if !matches!(message, StreamMessage::Done { .. }) {
                let _ = relay.send(message);
            }
        }
        processed
    };
    let mut read = poll_output_file_until_result(
        transcript,
        start,
        Some(token.clone()),
        &mut lines,
        || {
            let at = (pending.get().unwrap_or(start), opened.get());
            let mut tail = tail.borrow_mut();
            *tail = ended(at).map(|found| (at.0, found));
            unanswered.set(
                tail.is_none()
                    && crate::services::claude::hosted_unanswered_stop::settles(
                        &state, transcript, start, at.0,
                    ),
            );
            tail.is_none() && !unanswered.get()
        },
        |raw_end| {
            if let Some(processed) = pending.replace(Some(raw_end)) {
                let _ = offsets.send(StreamMessage::OutputOffset { offset: processed });
            }
        },
        &mut process,
        |lines| lines.terminal().is_some(),
        |file| opened.set(SourceFileIdentity::from_open_file(file)),
    )
    .map_err(|failure| failure.error)?;
    if let ReadOutputResult::SessionDied { offset } = read
        && let Some((from, tail)) = tail.take()
        && offset == from
    {
        process(&tail, &mut lines);
        read = ReadOutputResult::Completed {
            offset: offset + tail.len() as u64,
        };
    }
    let end = match read {
        ReadOutputResult::Completed { offset }
        | ReadOutputResult::Cancelled { offset }
        | ReadOutputResult::SessionDied { offset } => offset,
    };
    if let Some(raw_end) = pending.get() {
        let _ = sender.send(StreamMessage::OutputOffset {
            offset: raw_end.min(end),
        });
    }
    let kind = match (read, lines.terminal()) {
        (ReadOutputResult::Completed { .. }, Some(kind)) => kind,
        (ReadOutputResult::SessionDied { .. }, None)
            if unanswered.get()
                && *state.unanswered_stop.get_or_init(|| (start, end)) == (start, end) =>
        {
            NativeTerminalKind::Aborted
        }
        _ => return Ok(None),
    };
    let (result, session_id) = lines.result();
    let file = crate::services::provider::cancel_token_claude_interrupt::opened_file_identity(
        Some(&opened.get()),
    );
    Ok(Some(ClaudeTurnTerminal {
        start,
        kind,
        end,
        result,
        session_id,
        file,
    }))
}
