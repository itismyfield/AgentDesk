use super::*;
use Disposition::WithdrawnNotExecuted;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Waiting,
    Taken(u64),
    Attached,
    Running,
    Removed,
}
pub(super) struct Input<'a, B, K: DequeueKey + ?Sized = str> {
    pub(super) exact: Option<std::borrow::Cow<'a, K>>,
    pub(super) body: B,
    pub(super) owner: Option<usize>,
    pub(super) start: u64,
    pub(super) stage: Stage,
    pub(super) fifo: bool,
    pub(super) command: bool,
    pub(super) absorbed: bool,
    pub(super) absorbed_range: Option<(u64, u64)>,
    pub(super) pending: Option<PendingMembership>,
}

pub(super) fn finish_taken<B, K: DequeueKey + ?Sized>(inputs: &mut [Input<'_, B, K>], opened: u64) {
    for input in inputs {
        if matches!(input.stage, Stage::Taken(at) if at < opened) {
            input.stage = Stage::Removed;
        }
    }
}

pub(super) fn matching_inputs<B, K: DequeueKey + ?Sized>(
    inputs: &mut [Input<'_, B, K>],
    mut candidates: Vec<usize>,
    absorption: bool,
    command: bool,
    prompt: Option<&K>,
) -> Vec<usize> {
    let active = |&at: &usize| {
        let input = &inputs[at];
        match (input.stage, absorption, command) {
            (Stage::Removed, _, _) => false,
            (_, true, _) => !input.absorbed,
            (_, _, true) => !input.command,
            (stage, ..) => matches!(stage, Stage::Taken(_) | Stage::Attached),
        }
    };
    if absorption || command || candidates.iter().any(active) {
        candidates.retain(active);
        return candidates;
    }

    let Some(prompt) = prompt.map(DequeueKey::key) else {
        return Vec::new();
    };
    candidates.retain(|&at| {
        let input = &inputs[at];
        input.fifo
            && input.stage == Stage::Waiting
            && input.exact.as_deref().map(DequeueKey::key) == Some(prompt)
    });
    if let [at] = candidates.as_slice()
        && inputs
            .iter()
            .any(|i| i.exact.is_none() && matches!(i.stage, Stage::Waiting | Stage::Taken(_)))
    {
        inputs[*at].owner = None;
        candidates.clear();
    }
    candidates
}

pub(super) fn match_dequeue<B, K: DequeueKey + ?Sized>(
    inputs: &mut [Input<'_, B, K>],
    (body, end): (&K, u64),
    accepts: impl Fn(usize) -> bool,
    registered: &[&Registration],
    member: &[Option<Member>],
    results: &mut [Option<Evidence>],
) -> usize {
    let Some(at) = dequeue_target(inputs, body, |i| i.fifo, |i| i.exact.as_deref()) else {
        return 0;
    };
    if inputs[at].owner.is_some_and(|owner| !accepts(owner)) {
        return 0;
    }
    for stale in inputs[..at].iter_mut().filter(|i| i.fifo) {
        stale.owner = stale.owner.filter(|&owner| {
            member[owner].is_none()
                && results[owner].is_none()
                && registered[owner].receipts.is_empty()
        });
        settle_removed(stale, end, registered, results, WithdrawnNotExecuted);
        stale.fifo = false;
    }
    at
}

pub(super) fn settle_removed<B, K: DequeueKey + ?Sized>(
    input: &mut Input<'_, B, K>,
    end: u64,
    registered: &[&Registration],
    results: &mut [Option<Evidence>],
    disposition: Disposition,
) {
    if let Some(owner) = input.owner {
        results[owner] = Some(removed(registered[owner], (input.start, end), disposition));
    }
    input.exact = None;
    input.stage = Stage::Removed;
}

pub(super) fn removed(
    input: &Registration,
    range: (u64, u64),
    disposition: Disposition,
) -> Evidence {
    Evidence {
        namespace: input.namespace.clone(),
        ticket: input.ticket.clone(),
        run: None,
        range,
        absorbed_range: None,
        membership_range: None,
        membership_row: None,
        closer_range: None,
        disposition,
        supersedes: None,
        raw: None,
    }
}
