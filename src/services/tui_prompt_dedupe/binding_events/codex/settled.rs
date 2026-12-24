//! A pane's settled source and channel watermark from one strict ownership snapshot.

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

/// Herdr's hook may settle its own bare Pending without an ownership companion.
pub fn read_herdr(channel: u64, pane: &str, nonce: &str) -> io::Result<Option<SettledSource>> {
    read_inner(channel, pane, Some(nonce))
}

fn read_inner(
    channel: u64,
    pane: &str,
    herdr_nonce: Option<&str>,
) -> io::Result<Option<SettledSource>> {
    let _logs = lock_logs();
    let records = ownership_records(channel)?;
    let mut checked = std::collections::HashSet::new();
    let mut bare_pending = None;
    for logged in records.iter().filter(|l| l.event.tmux_session == pane) {
        if logged.event.provider != "codex" {
            return Ok(None);
        }
        let Some(ownership) = &logged.codex_ownership else {
            let event = &logged.event;
            match &event.new {
                BindingTarget::Pending { .. }
                    if herdr_nonce.is_some() && bare_pending.is_none() =>
                {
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
            continue;
        };
        if bare_pending.is_some() {
            return Ok(None);
        }
        if checked.insert(&ownership.context.execution_nonce) {
            let fold = fold_records(&ownership.context, &records)?;
            if !fold.pending.is_empty() || fold.conflicted || !neutral_after_proof(&fold) {
                return Ok(None);
            }
        }
    }
    if bare_pending.is_some() {
        return Ok(None);
    }
    let binding_seq = records.last().map_or(0, |logged| logged.event.seq);
    let latest = records.into_iter().rev().find_map(|logged| {
        if logged.event.tmux_session != pane {
            return None;
        }
        match logged.event.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
                Some(SettledSource {
                    source,
                    execution_nonce: logged.event.execution_nonce,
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

fn neutral_after_proof(fold: &Fold) -> bool {
    let Some(proof) = &fold.verified else {
        return true;
    };
    fold.legacy_unverified
        .iter()
        .filter(|event| event.seq > proof.seq)
        .all(|event| {
            let same = |source: &SourceId| {
                recorded_native(
                    event.seq,
                    source,
                    &proof.source,
                    &proof.ownership.canonical_witnesses,
                )
            };
            match &event.new {
                BindingTarget::Source(source) => {
                    same(source) && event.old.as_ref().is_none_or(same)
                }
                BindingTarget::Rejected { .. } => true,
                _ => false,
            }
        })
}
