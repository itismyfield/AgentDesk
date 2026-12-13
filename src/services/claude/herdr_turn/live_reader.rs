//! The live Herdr reader commits its timestamp boundary before streaming the turn.

use super::*;

/// Under settlement the transcript is read to this turn's own turn-end record, returned unsent;
/// offsets advance only over processed records. Idleness, EOF or a dead pane end no turn, but a
/// terminal its gone writer left without a newline (`ended`) is read and ends where the file does.
pub(super) fn read_to_provider_terminal(
    transcript: &str,
    start: u64,
    sender: &Sender<StreamMessage>,
    token: &Arc<CancelToken>,
    ended: impl Fn((u64, SourceFileIdentity)) -> Option<String>,
) -> Result<Option<ClaudeTurnTerminal>, String> {
    let Some(start) = start_offset::wait(transcript, start, token, &ended)? else {
        return Ok(None);
    };
    let mut lines = HerdrTurnLines::default();
    let opened = std::cell::Cell::new(SourceFileIdentity::Unavailable);
    let classifier = std::cell::Cell::new(None::<HerdrTurnLines>);
    let tail = std::cell::RefCell::new(None);
    // A buffer's raw end is sent only once a later read shows all its records were processed.
    let pending = std::cell::Cell::new(None::<u64>);
    // A stop delivered before any reply leaves no record to end on; its quiet turn ends here.
    let state = token.herdr_interrupt_state();
    let unanswered = std::cell::Cell::new(false);
    let (offsets, relay) = (sender.clone(), sender.clone());
    let (local, local_rx) = std::sync::mpsc::channel();
    let process = |line: &str, lines: &mut HerdrTurnLines, complete| {
        if let Some(scoped) = classifier.take() {
            *lines = scoped;
        }
        let processed = if complete {
            lines.process(line, &local)
        } else {
            lines.process_unterminated(line, &local)
        };
        // The turn's Done is the typed frame sent after the read, never the stream's own.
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
            let stopped = || {
                use crate::services::claude::herdr_unanswered_stop::settles;
                state
                    .as_deref()
                    .is_some_and(|state| settles(state, transcript, start, at.0))
            };
            unanswered.set(tail.is_none() && stopped());
            tail.is_none() && !unanswered.get()
        },
        || false,
        |raw_end| {
            if let Some(processed) = pending.replace(Some(raw_end)) {
                let _ = offsets.send(StreamMessage::OutputOffset { offset: processed });
            }
        },
        |line, lines| process(line, lines, true),
        |lines| lines.terminal().is_some(),
        |_| false,
        |_| {},
        |file| {
            let identity = SourceFileIdentity::from_open_file(file);
            opened.set(identity);
            let scope = (|| {
                let state = state.as_ref()?;
                let input = state.turn_start.get()?;
                let SourceFileIdentity::Unix { dev, ino } = identity else {
                    return None;
                };
                let session = input.source.file_stem()?.to_str()?;
                if token.turn_nonce().is_none_or(str::is_empty)
                    || input.execution_nonce.is_empty()
                    || input.submitted_at.is_none()
                    || input.source.as_path() != Path::new(transcript)
                    || start < input.offset
                {
                    return None;
                }
                let pinned = match input.file {
                    Some(pinned) => pinned == (dev, ino),
                    None if input.offset == 0 => {
                        let event = latest_logged(
                            state.owner.channel_id.parse().ok()?,
                            &state.owner.logical_key,
                        )?;
                        let (BindingTarget::Source(source)
                        | BindingTarget::Resolved { source, .. }) = event.new
                        else {
                            return None;
                        };
                        event.execution_nonce.as_deref() == Some(input.execution_nonce.as_str())
                            && source.session_id == session
                            && source.path == input.source
                            && (source.dev, source.ino) == (dev, ino)
                    }
                    None => false,
                };
                if !pinned {
                    return None;
                }
                let idle = terminal_replay::classifier_prefix_idle(file, start, session)?;
                Some(HerdrTurnLines::in_classifier_source(session, idle))
            })();
            classifier.set(scope);
        },
    )
    .map_err(|failure| failure.error)?;
    if let ReadOutputResult::SessionDied { offset } = read
        && let Some((from, tail)) = tail.take()
        && offset == from
    {
        process(&tail, &mut lines, false);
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
                && state.as_deref().is_some_and(|state| {
                    let range = *state.unanswered_stop.get_or_init(|| (start, end));
                    range == (start, end)
                }) =>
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
