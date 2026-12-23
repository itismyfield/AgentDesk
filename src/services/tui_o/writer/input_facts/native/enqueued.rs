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
pub(super) struct Input<'a, B> {
    pub(super) exact: Option<std::borrow::Cow<'a, str>>,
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

#[derive(Clone)]
pub(super) struct PendingMembership {
    pub(super) range: (u64, u64),
    pub(super) row: Option<String>,
}

#[derive(Clone)]
pub(super) struct Member {
    pub(super) absorbed_range: Option<(u64, u64)>,
    pub(super) run: Run,
    pub(super) range: (u64, u64),
    pub(super) row: Option<String>,
}

pub(super) fn finish_taken<B>(inputs: &mut [Input<'_, B>], opened: u64) {
    for input in inputs {
        if matches!(input.stage, Stage::Taken(at) if at < opened) {
            input.stage = Stage::Removed;
        }
    }
}

pub(super) fn matching_inputs<B>(
    inputs: &mut [Input<'_, B>],
    mut candidates: Vec<usize>,
    absorption: bool,
    command: bool,
    prompt: Option<&str>,
) -> Vec<usize> {
    let active = |&at: &usize| {
        let input = &inputs[at];
        match (input.stage, absorption, command) {
            (Stage::Removed, _, _) => false,
            (_, true, _) => !input.absorbed,
            (_, _, true) => !input.command,
            (Stage::Taken(_) | Stage::Attached, ..) => true,
            _ => false,
        }
    };
    if absorption || command || candidates.iter().any(active) {
        candidates.retain(active);
        return candidates;
    }

    let Some(prompt) = prompt.map(dequeue_key) else {
        return Vec::new();
    };
    candidates.retain(|&at| {
        let input = &inputs[at];
        input.fifo
            && input.stage == Stage::Waiting
            && input.exact.as_deref().map(dequeue_key) == Some(prompt)
    });
    if let [at] = candidates.as_slice() {
        inputs[*at].fifo = false;
        if inputs
            .iter()
            .any(|i| i.exact.is_none() && matches!(i.stage, Stage::Waiting | Stage::Taken(_)))
        {
            candidates.clear();
        }
    }
    candidates
}

pub(super) fn match_dequeue<B>(
    inputs: &mut [Input<'_, B>],
    (body, end): (&str, u64),
    accepts: impl Fn(usize) -> bool,
    registered: &[&Registration],
    results: &mut [Option<Evidence>],
) -> usize {
    let Some(at) = dequeue_target(inputs, body, |i| i.fifo, |i| i.exact.as_deref()) else {
        return 0;
    };
    if inputs[at].owner.is_some_and(|owner| !accepts(owner)) {
        return 0;
    }
    for stale in inputs[..at].iter_mut().filter(|i| i.fifo) {
        stale.owner = stale
            .owner
            .filter(|&owner| registered[owner].receipts.is_empty());
        settle_removed(stale, end, registered, results, WithdrawnNotExecuted);
        stale.fifo = false;
    }
    at
}

pub(super) fn settle_removed<B>(
    input: &mut Input<'_, B>,
    end: u64,
    registered: &[&Registration],
    results: &mut [Option<Evidence>],
    disposition: Disposition,
) {
    if let Some(owner) = input.owner {
        results[owner] = Some(Evidence {
            namespace: registered[owner].namespace.clone(),
            ticket: registered[owner].ticket.clone(),
            run: None,
            range: (input.start, end),
            absorbed_range: None,
            membership_range: None,
            membership_row: None,
            closer_range: None,
            disposition,
            supersedes: None,
            raw: None,
        });
    }
    input.exact = None;
    input.stage = Stage::Removed;
}
