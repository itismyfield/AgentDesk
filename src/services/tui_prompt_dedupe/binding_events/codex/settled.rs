use super::*;

pub struct SettledSource {
    pub source: SourceId,
    pub execution_nonce: Option<String>,
    pub binding_seq: u64,
}

#[cfg(any(test, feature = "test-support"))]
pub fn read(channel: u64, pane: &str) -> io::Result<Option<SettledSource>> {
    read_inner(channel, pane, None)
}

pub fn read_herdr(channel: u64, pane: &str, nonce: &str) -> io::Result<Option<SettledSource>> {
    read_inner(channel, pane, Some(nonce))
}

fn settled_log(channel: u64) -> io::Result<std::sync::Arc<LogRead<Logged>>> {
    let invalid = |message: &str| io::Error::new(io::ErrorKind::InvalidData, message);
    let path = log_path(channel)?.ok_or_else(|| invalid("Codex binding log unavailable"))?;
    let read = read_log::<Logged>(&path)?;
    if read.lines != read.records.len() as u64 {
        return Err(invalid("unreadable Codex binding history"));
    }
    if read
        .records
        .iter()
        .zip(1..)
        .any(|(logged, seq)| logged.event.seq != seq || logged.event.channel_id != channel)
    {
        return Err(invalid("Codex binding history sequence/channel mismatch"));
    }
    Ok(read)
}

fn read_inner(
    channel: u64,
    pane: &str,
    herdr_nonce: Option<&str>,
) -> io::Result<Option<SettledSource>> {
    let _logs = lock_logs();
    let log = settled_log(channel)?;
    let mut bare_pending = None;
    for event in log
        .records
        .iter()
        .map(|logged| &logged.event)
        .filter(|event| event.tmux_session == pane)
    {
        if event.provider != "codex" {
            return Ok(None);
        }
        match &event.new {
            BindingTarget::Pending { .. } if herdr_nonce.is_some() && bare_pending.is_none() => {
                bare_pending = Some(event);
            }
            BindingTarget::Resolved {
                pending_seq,
                source,
            } if bare_pending
                .take()
                .is_some_and(|pending| resolves(pending, event, *pending_seq, source)) => {}
            BindingTarget::Rejected { .. } => {}
            BindingTarget::Source(_) if bare_pending.is_none() => {}
            _ => return Ok(None),
        }
    }
    if bare_pending.is_some() {
        return Ok(None);
    }
    let binding_seq = log.records.last().map_or(0, |logged| logged.event.seq);
    let latest = log.records.iter().rev().find_map(|logged| {
        if logged.event.tmux_session != pane {
            return None;
        }
        match &logged.event.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
                Some(SettledSource {
                    source: source.clone(),
                    execution_nonce: logged.event.execution_nonce.clone(),
                    binding_seq,
                })
            }
            _ => None,
        }
    });
    Ok(latest.filter(|settled| {
        herdr_nonce.is_none_or(|nonce| settled.execution_nonce.as_deref() == Some(nonce))
    }))
}

fn resolves(pending: &BindingEvent, event: &BindingEvent, seq: u64, source: &SourceId) -> bool {
    let BindingTarget::Pending {
        payload_session_id,
        payload_transcript_path,
    } = &pending.new
    else {
        return false;
    };
    pending.seq == seq
        && pending
            .execution_nonce
            .as_ref()
            .is_some_and(|nonce| !nonce.is_empty() && event.execution_nonce.as_ref() == Some(nonce))
        && pending.old == event.old
        && pending.cause == event.cause
        && payload_session_id == &source.session_id
        && payload_transcript_path
            .as_deref()
            .is_none_or(|path| codex_tui_rollout_paths_same(Path::new(path), &source.path))
}

#[cfg(test)]
#[path = "settled_tests.rs"]
mod tests;
