//! The evidence reduction: one pass over a prefix's facts that settles each registered input.
use super::*;
use std::collections::HashMap;

/// Positions by body hash, so a lookup visits only the entries that share a hash with its query.
#[derive(Default)]
pub(super) struct BodyIndex {
    by_hash: HashMap<String, Vec<usize>>,
}

impl BodyIndex {
    pub(super) fn push(&mut self, at: usize, hashes: &[String]) {
        for hash in hashes {
            self.by_hash.entry(hash.clone()).or_default().push(at);
        }
    }

    /// The positions a linear `same_body` scan accepts: ascending, each once.
    pub(super) fn candidates(&self, query: &[String]) -> Vec<usize> {
        let mut found: Vec<usize> = query
            .iter()
            .filter_map(|hash| self.by_hash.get(hash))
            .flatten()
            .copied()
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }
}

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
    absorbed_range: Option<(u64, u64)>,
    pending: Option<PendingMembership>,
}

#[derive(Clone)]
struct PendingMembership {
    range: (u64, u64),
    row: Option<String>,
}

#[derive(Clone)]
struct Member {
    absorbed_range: Option<(u64, u64)>,
    run: Run,
    range: (u64, u64),
    row: Option<String>,
}

impl Member {
    fn close(
        &self,
        registration: &Registration,
        range: (u64, u64),
        disposition: Disposition,
    ) -> Evidence {
        Evidence {
            namespace: registration.namespace.clone(),
            ticket: registration.ticket.clone(),
            run: Some(self.run.clone()),
            range: (self.range.1, range.1),
            absorbed_range: self.absorbed_range,
            membership_range: Some(self.range),
            membership_row: self.row.clone(),
            closer_range: Some(range),
            disposition,
            supersedes: None,
            raw: None,
        }
    }
}

fn replacement(record: &Fact) -> Option<&[String]> {
    match &record.event {
        Some(Event::Prompt {
            hashes,
            followed_by_reply: true,
        }) if !record.meta
            && record.row.as_deref().is_some_and(|r| !r.is_empty())
            && record.boundaries.is_empty() =>
        {
            Some(hashes)
        }
        _ => None,
    }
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
    let superseding_rows: Vec<_> = records
        .iter()
        .filter_map(|f| {
            let hashes = f.interrupt.as_deref().or_else(|| replacement(f))?;
            Some((f.range, f.row.as_deref()?, hashes))
        })
        .collect();
    let registered: Vec<_> = registrations
        .iter()
        .filter(|r| {
            (r.candidate || terminal::superseding(r, &superseding_rows)) && r.matches(binding)
        })
        .collect();
    let windows: Vec<_> = registered
        .iter()
        .map(|r| notice_absorption::Window::new(r, notices.as_deref()))
        .collect();
    let mut frames = BodyIndex::default();
    for (i, registration) in registered.iter().enumerate() {
        frames.push(i, std::slice::from_ref(&registration.frame_hash));
    }
    let mut enqueues = BodyIndex::default();
    for (at, fact) in records.iter().enumerate() {
        if let Some(Event::Enqueue(body)) = &fact.event {
            enqueues.push(at, body);
        }
    }
    let mut bodies = BodyIndex::default();
    let mut fifo_head = 0;
    let mut inputs: Vec<Input> = vec![];
    let mut run: Option<Run> = None;
    let mut last_boundary = 0;
    let mut member: Vec<Option<Member>> = vec![None; registered.len()];
    let mut results: Vec<Option<Evidence>> = vec![None; registered.len()];
    let mut ambiguous = vec![false; registered.len()];
    let mut barriers = vec![None; registered.len()];
    let mut consumed_command = None;
    for (index, record) in records.iter().chain(closer).enumerate() {
        if let Some(Event::Prompt { hashes, .. }) = &record.event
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
                        Ok(Some(_)) if owned.run.task_opener(owned.range.0) => ambiguous[i] = true,
                        Ok(Some(barrier)) => {
                            if replacement(record).is_some()
                                && owned.range.0 == owned.run.start
                                && owned.run.native_id == owned.row
                                && registered[i].receipts.contains(&barrier.membership_row)
                            {
                                results[i] = Some(owned.close(
                                    registered[i],
                                    record.range,
                                    Disposition::Cancelled,
                                ));
                            }
                            barriers[i] = Some(barrier);
                        }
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
                    let previous_boundary = std::mem::replace(&mut last_boundary, range.1);
                    let opened = Run {
                        start: range.0,
                        native_id: native_turn_id.clone(),
                        classifier_task: record.classifier_task,
                    };
                    run = Some(opened.clone());
                    if record.classifier_task {
                        continue;
                    }
                    for input in &mut inputs {
                        if input.stage != Stage::Attached {
                            continue;
                        }
                        let Some(owner) = input.owner else { continue };
                        let registration = registered[owner];
                        let Some(pending) = &input.pending else {
                            continue;
                        };
                        let window = &windows[owner];
                        // An assistant opener has no input receipt. The preceding command does.
                        let opens_command = input.command
                            && record.event.is_none()
                            && pending.range.0 >= previous_boundary
                            && window.contains(record.range.0)
                            && pending
                                .row
                                .as_ref()
                                .is_some_and(|row| registration.receipts.contains(row));
                        if member[owner].is_some()
                            || !(opens_command || window.accepts_row(registration, record))
                        {
                            continue;
                        }
                        let prompt_matches = record.event.as_ref()
                        .is_some_and(|event| matches!(event, Event::Prompt { hashes: body, .. } if same_body(body, &input.body)));
                        member[owner] = Some(Member {
                            absorbed_range: input.absorbed_range,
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
                Edge::Closed {
                    range,
                    aborted,
                    classifier,
                } => {
                    last_boundary = range.1;
                    if let Some(closing) = run.take() {
                        for (i, membership) in member.iter().enumerate() {
                            if let Some(owned) = membership
                                && owned.run == closing
                                && classifier.as_ref().map_or(
                                    !closing.task_opener(owned.range.0),
                                    |target| {
                                        owned.range.0 == closing.start
                                            && owned.row.as_ref() == Some(target)
                                            && registered[i].receipts.contains(target)
                                    },
                                )
                                && !ambiguous[i]
                                && barriers[i].is_none()
                            {
                                results[i] = Some(owned.close(
                                    registered[i],
                                    *range,
                                    if *aborted {
                                        Disposition::Cancelled
                                    } else {
                                        Disposition::Executed
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }
        let eligible = |i: usize| windows[i].contains(record.range.0);
        if record.classifier_task {
            let (Some(current), Some(row), Some(fact)) = (&run, &record.row, &record.receipt)
            else {
                continue;
            };
            if current.start != record.range.0 || current.native_id.as_ref() != Some(row) {
                continue;
            }
            let confirming = membership.is_some();
            let mut proofs = registered.iter().enumerate().filter(|(i, r)| {
                eligible(*i)
                    && fact.classifier_member(r)
                    && (r.receipts.contains(row) || (confirming && r.receipts.is_empty()))
            });
            let (Some((owner, registration)), None) = (proofs.next(), proofs.next()) else {
                continue;
            };
            if let Some(record_member) = membership.as_mut() {
                record_member(registration, record.range, Some(row));
            }
            if registration.receipts.contains(row) {
                if member[owner].is_some() {
                    ambiguous[owner] = true;
                    results[owner] = None;
                } else {
                    member[owner] = Some(Member {
                        absorbed_range: None,
                        run: current.clone(),
                        range: record.range,
                        row: Some(row.clone()),
                    });
                }
            }
            continue;
        }
        let candidate = |body: &[String], receipt: bool| {
            let candidates: Vec<_> = frames
                .candidates(body)
                .into_iter()
                .filter(|&i| {
                    eligible(i)
                        && (!receipt
                            || record.row.as_deref().is_some_and(|uuid| {
                                registered[i].receipts.iter().any(|known| known == uuid)
                            }))
                })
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
                let owner = candidate(body, false)
                    .filter(|&i| windows[i].unique_enqueue(records, &enqueues, body));
                bodies.push(inputs.len(), body);
                inputs.push(Input {
                    body: body.clone(),
                    owner,
                    start: record.range.0,
                    stage: Stage::Waiting,
                    fifo: true,
                    command: false,
                    absorbed: false,
                    absorbed_range: None,
                    pending: None,
                });
            }
            Event::Dequeue => {
                // `fifo` only ever turns false, so the first queued input never moves back.
                while inputs.get(fifo_head).is_some_and(|input| !input.fifo) {
                    fifo_head += 1;
                }
                if let Some(input) = inputs.get_mut(fifo_head) {
                    input.fifo = false;
                    if input.stage == Stage::Waiting {
                        input.stage = Stage::Taken;
                    }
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
                let matches: Vec<_> = bodies
                    .candidates(body)
                    .into_iter()
                    .filter(|&at| {
                        matches!(
                            inputs[at].stage,
                            Stage::Waiting | Stage::Taken | Stage::Attached
                        )
                    })
                    .collect();
                if let [at] = matches.as_slice() {
                    // Claude can log consumption as a bare remove followed by its command.
                    // Require both exact bodies and the unique enqueue's registered owner.
                    if !delivered
                        && let Some(owner) = inputs[*at].owner
                        && let Some(remove) = &record.receipt
                        && let Some(next) = records.get(index + 1)
                        && let Some(command) = &next.receipt
                        && command.is_command()
                        && enqueues.candidates(body).into_iter().any(|enqueue_index| {
                            let enqueue = &records[enqueue_index];
                            enqueue.range.0 == inputs[*at].start
                                && enqueue.receipt.as_ref().is_some_and(|fact| {
                                    fact.hashes.contains(&registered[owner].exact_frame_hash)
                                })
                        })
                        && remove.hashes.contains(&registered[owner].exact_frame_hash)
                        && command.hashes.contains(&registered[owner].exact_frame_hash)
                        && windows[owner].accepts_row(registered[owner], next)
                    {
                        consumed_command = Some(index + 1);
                        continue;
                    }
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
            | Event::Prompt { hashes: body, .. } => {
                let absorption = matches!(event, Event::Absorbed(_));
                let command = matches!(event, Event::Human(_) | Event::Command(_));
                let receipt = candidate(body, true);
                if receipt.is_none()
                    && (record.meta
                        || (matches!(event, Event::Command(_)) && consumed_command != Some(index)))
                {
                    continue;
                }
                let matches: Vec<_> = bodies
                    .candidates(body)
                    .into_iter()
                    .filter(|&at| {
                        let i = &inputs[at];
                        i.stage != Stage::Removed
                            && if absorption {
                                !i.absorbed
                            } else if command {
                                !i.command
                            } else {
                                matches!(i.stage, Stage::Taken | Stage::Attached)
                            }
                    })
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
                        if absorption || !bodies.candidates(body).is_empty() {
                            return None;
                        }
                        let fact = record.receipt.as_ref()?;
                        candidate(body, false).filter(|&i| {
                            registered[i].receipts.is_empty()
                                && fact.hashes.contains(&registered[i].exact_frame_hash)
                        })
                    });
                if let Some(at) = at {
                    if absorption
                        && owner.is_none()
                        && run.is_some()
                        && inputs[at].owner.is_none()
                        && let Some(notices) = notices.as_deref_mut()
                        && !frames.candidates(body).into_iter().any(eligible)
                    {
                        notices.unowned.insert(record.range, inputs[at].start);
                    }
                    if absorption
                        && let Some(bound) = inputs[at].owner
                        && windows[bound].contains(record.range.0)
                        && windows[bound].unique_enqueue(records, &enqueues, body)
                        && record.notice_absorption.as_ref().is_some_and(|remove| {
                            remove.matches_exact_frame(&registered[bound].exact_frame_hash)
                        })
                        && enqueues.candidates(body).into_iter().any(|index| {
                            let enqueue = &records[index];
                            enqueue.range.0 == inputs[at].start
                                && enqueue.receipt.as_ref().is_some_and(|fact| {
                                    fact.hashes.contains(&registered[bound].exact_frame_hash)
                                })
                        })
                    {
                        inputs[at].absorbed = true;
                        inputs[at].absorbed_range = Some(record.range);
                        if let Some(member) = member[bound].as_mut()
                            && run.as_ref() == Some(&member.run)
                        {
                            member.absorbed_range = Some(record.range);
                        }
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
                } else if let Some(owner) = receipt
                    && matches!(event, Event::Human(_))
                    && matches.is_empty()
                    && run.is_none()
                {
                    // A confirmed command may be the only input row before the run starts.
                    bodies.push(inputs.len(), body);
                    inputs.push(Input {
                        body: body.clone(),
                        owner: Some(owner),
                        start: record.range.0,
                        stage: Stage::Attached,
                        fifo: false,
                        command: true,
                        absorbed: false,
                        absorbed_range: None,
                        pending: Some(PendingMembership {
                            range: record.range,
                            row: record.row.clone(),
                        }),
                    });
                }
                if let Some(record_member) = membership.as_mut() {
                    let receipt_owner = owner.or_else(|| {
                        if !matches!(event, Event::Prompt { .. }) {
                            return None;
                        }
                        let candidates: Vec<_> = bodies
                            .candidates(body)
                            .into_iter()
                            .map(|at| &inputs[at])
                            .filter(|i| i.stage == Stage::Running && i.command)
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
                            absorbed_range: at.and_then(|at| {
                                (inputs[at].owner == Some(owner))
                                    .then_some(inputs[at].absorbed_range)
                                    .flatten()
                            }),
                            run: current.clone(),
                            range: record.range,
                            row: record.row.as_deref().map(str::to_string),
                        });
                    }
                }
            }
        }
    }
    let mut fingerprint = String::new();
    for (i, proof) in barriers.iter_mut().enumerate() {
        let Some(proof) = proof else { continue };
        if let Some(stored) = &registered[i].barrier {
            if stored.through > through {
                results[i] = None;
            }
            proof.through = stored.through;
            proof
                .registrations_fingerprint
                .clone_from(&stored.registrations_fingerprint);
        } else {
            if fingerprint.is_empty() {
                fingerprint = registrations_fingerprint(registrations)?;
            }
            proof.through = through;
            proof.registrations_fingerprint.clone_from(&fingerprint);
        }
    }
    let evidence = results
        .into_iter()
        .enumerate()
        .filter_map(|(i, result)| {
            if ambiguous[i] {
                return None;
            }
            terminal::seal(registered[i], barriers[i].as_ref(), result?)
        })
        .collect();
    let barriers = barriers
        .into_iter()
        .enumerate()
        .filter_map(|(i, proof)| proof.filter(|_| registered[i].candidate))
        .collect();
    Ok(Analysis { evidence, barriers })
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
            absorbed_range: None,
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
