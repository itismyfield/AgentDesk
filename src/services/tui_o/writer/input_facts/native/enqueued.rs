use super::*;
use Disposition::WithdrawnNotExecuted;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Waiting,
    Taken,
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

pub(super) fn matches_input<B>(
    inputs: &[Input<'_, B>],
    at: usize,
    absorption: bool,
    command: bool,
    body: Option<&str>,
) -> bool {
    let input = &inputs[at];
    match (input.stage, absorption, command) {
        (Stage::Removed, _, _) => false,
        (_, true, _) => !input.absorbed,
        (_, _, true) => !input.command,
        (Stage::Taken | Stage::Attached, ..) => true,
        (Stage::Running, ..) => false,
        (Stage::Waiting, ..) => {
            let Some((queued, prompt)) = input.exact.as_deref().zip(body) else {
                return false;
            };
            input.owner.is_some()
                && dequeue_key(queued) == dequeue_key(prompt)
                && !inputs[..at]
                    .iter()
                    .any(|i| i.fifo || i.stage == Stage::Taken)
        }
    }
}

pub(super) fn match_dequeue<B>(
    inputs: &mut [Input<'_, B>],
    (body, end): (&str, u64),
    accepts: impl Fn(usize) -> bool,
    member: &[Option<Member>],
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
