//! The evidence reduction: one pass over a prefix's facts that settles each registered input.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Waiting,
    Taken,
    Attached,
    Running,
    Removed,
}
struct Input {
    body: Vec<String>,
    owner: Option<usize>,
    start: u64,
    stage: Stage,
    fifo: bool,
    command: bool,
    absorbed: bool,
    pending: Option<PendingMembership>,
}

#[derive(Clone)]
struct PendingMembership {
    range: (u64, u64),
    row: Option<String>,
}

#[derive(Clone)]
struct Member {
    run: Run,
    range: (u64, u64),
    row: Option<String>,
}

pub(super) fn same_body(a: &[String], b: &[String]) -> bool {
    b.iter().any(|hash| a.contains(hash))
}

type MembershipRecorder<'a> = &'a mut dyn FnMut(&Registration, (u64, u64), Option<&str>);

pub(super) fn reduce(
    binding: &SourceBinding,
    (records, closer): (&[Fact], Option<&Fact>),
    registrations: &[Registration],
    through: u64,
    mut membership: Option<MembershipRecorder<'_>>,
    mut notices: Option<&mut notice_absorption::NoticeFold<'_>>,
) -> Result<Analysis, String> {
    if binding.provider != ShadowProvider::Claude {
        return Ok(Analysis::default());
    }
    let interrupts: Vec<_> = records
        .iter()
        .filter_map(|f| Some((f.range, f.row.as_deref()?, f.interrupt.as_deref()?)))
        .collect();
    let registered: Vec<_> = registrations
        .iter()
        .filter(|r| (r.candidate || terminal::superseding(r, &interrupts)) && r.matches(binding))
        .collect();
    let windows: Vec<_> = registered
        .iter()
        .map(|r| notice_absorption::Window::new(r, notices.as_deref()))
        .collect();
    let mut inputs: Vec<Input> = vec![];
    let mut run: Option<Run> = None;
    let mut member: Vec<Option<Member>> = vec![None; registered.len()];
    let mut results: Vec<Option<Evidence>> = vec![None; registered.len()];
    let mut ambiguous = vec![false; registered.len()];
    let mut barriers = vec![None; registered.len()];
    let mut unmatched_dequeue = false;
    for record in records.iter().chain(closer) {
        if let Some(Event::Prompt(hashes)) = &record.event
            && !record.meta
        {
            for (i, owned) in member.iter().enumerate() {
                if let Some(owned) = owned
                    && owned.range.1 <= record.range.0
                    && results[i].is_none()
                    && barriers[i].is_none()
                    && !ambiguous[i]
                {
                    match terminal::foreign_prompt(
                        registrations,
                        binding,
                        registered[i],
                        (owned.range, owned.row.as_deref()),
                        (record.range, record.row.as_deref(), hashes),
                    ) {
                        Ok(Some(barrier)) => barriers[i] = Some(barrier),
                        Err(()) => ambiguous[i] = true,
                        Ok(None) => {}
                    }
                }
            }
        }
        let mut opened_members = Vec::new();
        for boundary in &record.boundaries {
            match boundary {
                Edge::Opened {
                    range,
                    native_turn_id,
                } => {
                    let opened = Run {
                        start: range.0,
                        native_id: native_turn_id.clone(),
                    };
                    run = Some(opened.clone());
                    for input in &mut inputs {
                        if !matches!(input.stage, Stage::Taken | Stage::Attached) {
                            continue;
                        }
                        let Some(owner) = input.owner else { continue };
                        let registration = registered[owner];
                        if !windows[owner].accepts_row(registration, record)
                            || member[owner].is_some()
                        {
                            continue;
                        }
                        let Some(pending) = &input.pending else {
                            continue;
                        };
                        let prompt_matches = record.event.as_ref()
                        .is_some_and(|event| matches!(event, Event::Prompt(body) if same_body(body, &input.body)));
                        member[owner] = Some(Member {
                            run: opened.clone(),
                            range: if prompt_matches {
                                record.range
                            } else {
                                pending.range
                            },
                            row: if prompt_matches {
                                record.row.as_deref().map(str::to_string)
                            } else {
                                pending.row.clone()
                            },
                        });
                        if let (Some(record_member), Some(owned)) =
                            (membership.as_mut(), &member[owner])
                        {
                            record_member(registration, owned.range, owned.row.as_deref());
                        }
                        input.stage = Stage::Running;
                        opened_members.push(owner);
                    }
                }
                Edge::Closed { range, aborted, .. } => {
                    if let Some(closing) = run.take() {
                        for (i, membership) in member.iter().enumerate() {
                            if let Some(owned) = membership
                                && owned.run == closing
                                && !ambiguous[i]
                                && barriers[i].is_none()
                            {
                                results[i] = Some(Evidence {
                                    namespace: registered[i].namespace.clone(),
                                    ticket: registered[i].ticket.clone(),
                                    run: Some(owned.run.clone()),
                                    range: (owned.range.1, range.1),
                                    membership_range: Some(owned.range),
                                    membership_row: owned.row.clone(),
                                    closer_range: Some(*range),
                                    disposition: if *aborted {
                                        Disposition::Cancelled
                                    } else {
                                        Disposition::Executed
                                    },
                                    supersedes: None,
                                    raw: None,
                                });
                            }
                        }
                    }
                }
            }
        }
        let eligible = |i: usize| windows[i].contains(record.range.0);
        let candidate = |body: &[String], receipt: bool| {
            let candidates: Vec<_> = registered
                .iter()
                .enumerate()
                .filter(|(i, r)| {
                    eligible(*i)
                        && body.contains(&r.frame_hash)
                        && (!receipt
                            || record
                                .row
                                .as_deref()
                                .is_some_and(|uuid| r.receipts.iter().any(|known| known == uuid)))
                })
                .map(|(i, _)| i)
                .collect();
            if candidates.len() == 1 {
                candidates.first().copied()
            } else {
                None
            }
        };
        let Some(event) = &record.event else {
            continue;
        };
        match event {
            Event::Enqueue(body) => {
                let owner =
                    candidate(body, false).filter(|&i| windows[i].unique_enqueue(records, body));
                inputs.push(Input {
                    body: body.clone(),
                    owner,
                    start: record.range.0,
                    stage: Stage::Waiting,
                    fifo: true,
                    command: false,
                    absorbed: false,
                    pending: None,
                });
            }
            Event::Dequeue => {
                if let Some(input) = inputs.iter_mut().find(|input| input.fifo) {
                    input.fifo = false;
                    if input.stage == Stage::Waiting {
                        input.stage = Stage::Taken;
                        input.pending = Some(PendingMembership {
                            range: record.range,
                            row: None,
                        });
                    }
                } else {
                    unmatched_dequeue = true;
                }
            }
            Event::WithdrawAll => {
                for input in &mut inputs {
                    if matches!(input.stage, Stage::Waiting | Stage::Taken | Stage::Attached) {
                        settle_removed(
                            input,
                            record.range.1,
                            &registered,
                            &mut results,
                            Disposition::WithdrawnNotExecuted,
                        );
                        input.fifo = false;
                    }
                }
            }
            Event::Withdraw(body) | Event::Delivered(body) => {
                let delivered = matches!(event, Event::Delivered(_));
                let matches: Vec<_> = inputs
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| {
                        same_body(&i.body, body)
                            && matches!(i.stage, Stage::Waiting | Stage::Taken | Stage::Attached)
                    })
                    .map(|(at, _)| at)
                    .collect();
                if let [at] = matches.as_slice() {
                    settle_removed(
                        &mut inputs[*at],
                        record.range.1,
                        &registered,
                        &mut results,
                        if delivered {
                            Disposition::TransferredUnverified
                        } else {
                            Disposition::WithdrawnNotExecuted
                        },
                    );
                    if delivered {
                        inputs[*at].fifo = false;
                    }
                }
            }
            Event::Absorbed(body)
            | Event::Human(body)
            | Event::Command(body)
            | Event::Prompt(body) => {
                let absorption = matches!(event, Event::Absorbed(_));
                let command = matches!(event, Event::Human(_) | Event::Command(_));
                let receipt = candidate(body, true);
                if receipt.is_none() && (matches!(event, Event::Command(_)) || record.meta) {
                    continue;
                }
                let matches: Vec<_> = inputs
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| {
                        same_body(&i.body, body)
                            && i.stage != Stage::Removed
                            && if absorption {
                                !i.absorbed
                            } else if command {
                                !i.command
                            } else {
                                matches!(i.stage, Stage::Taken | Stage::Attached)
                            }
                    })
                    .map(|(at, _)| at)
                    .collect();
                let at = if let [at] = matches.as_slice() {
                    Some(*at)
                } else {
                    None
                };
                let owner = receipt
                    .or_else(|| {
                        at.and_then(|at| inputs[at].owner)
                            .filter(|i| windows[*i].accepts_row(registered[*i], record))
                    })
                    .or_else(|| {
                        (matches.is_empty()
                            && !absorption
                            && !unmatched_dequeue
                            && !inputs.iter().any(|input| same_body(&input.body, body)))
                        .then(|| {
                            candidate(body, false).filter(|i| registered[*i].receipts.is_empty())
                        })
                        .flatten()
                    });
                if let Some(at) = at {
                    if absorption
                        && owner.is_none()
                        && run.is_some()
                        && inputs[at].owner.is_none()
                        && let Some(notices) = notices.as_deref_mut()
                        && !registered
                            .iter()
                            .enumerate()
                            .any(|(i, r)| eligible(i) && body.contains(&r.frame_hash))
                    {
                        notices.unowned.insert(record.range, inputs[at].start);
                    }
                    if inputs[at]
                        .owner
                        .is_some_and(|i| !windows[i].accepts_row(registered[i], record))
                    {
                        continue;
                    }
                    let input = &mut inputs[at];
                    input.command |= command;
                    input.absorbed |= absorption;
                    input.fifo = false;
                    input.pending = Some(PendingMembership {
                        range: record.range,
                        row: record.row.as_deref().map(str::to_string),
                    });
                    input.stage = if run.is_some() {
                        Stage::Running
                    } else {
                        Stage::Attached
                    };
                }
                if let Some(record_member) = membership.as_mut() {
                    let receipt_owner = owner.or_else(|| {
                        if !matches!(event, Event::Prompt(_)) {
                            return None;
                        }
                        let candidates: Vec<_> = inputs
                            .iter()
                            .filter(|i| {
                                same_body(&i.body, body) && i.stage == Stage::Running && i.command
                            })
                            .filter_map(|i| i.owner)
                            .collect();
                        let [owner] = candidates.as_slice() else {
                            return None;
                        };
                        Some(*owner)
                    });
                    if let Some(owner) = receipt_owner
                        && member[owner]
                            .as_ref()
                            .is_none_or(|m| run.as_ref() == Some(&m.run))
                    {
                        record_member(registered[owner], record.range, record.row.as_deref());
                    }
                }
                if let (Some(owner), Some(current)) = (owner, &run) {
                    if let Some(old) = &member[owner] {
                        if old.run != *current || (at.is_none() && !opened_members.contains(&owner))
                        {
                            ambiguous[owner] = true;
                            results[owner] = None;
                        }
                    } else {
                        member[owner] = Some(Member {
                            run: current.clone(),
                            range: record.range,
                            row: record.row.as_deref().map(str::to_string),
                        });
                    }
                }
            }
        }
    }
    if unmatched_dequeue {
        return Err("native FIFO is missing its enqueue".into());
    }
    let fingerprint = registrations_fingerprint(registrations)?;
    Ok(Analysis {
        evidence: results
            .into_iter()
            .enumerate()
            .filter_map(|(i, result)| {
                (!ambiguous[i] && barriers[i].is_none())
                    .then_some(result)
                    .flatten()
                    .and_then(|evidence| terminal::seal(registered[i], evidence))
            })
            .collect(),
        barriers: barriers
            .into_iter()
            .enumerate()
            .filter_map(|(i, proof)| proof.filter(|_| registered[i].candidate))
            .map(|mut proof| {
                proof.through = through;
                proof.registrations_fingerprint = fingerprint.clone();
                proof
            })
            .collect(),
    })
}

fn settle_removed(
    input: &mut Input,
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
            membership_range: None,
            membership_row: None,
            closer_range: None,
            disposition,
            supersedes: None,
            raw: None,
        });
    }
    input.stage = Stage::Removed;
}
