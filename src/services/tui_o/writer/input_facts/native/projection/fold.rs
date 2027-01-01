use super::super::enqueued::{
    Input, Stage, finish_taken, match_dequeue, matching_inputs, settle_removed,
};
use super::window::accepts_row;
use super::*;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Tools {
    pending: std::collections::HashSet<String>,
    last_call: Option<u64>,
}

impl Tools {
    fn running(&self) -> Option<u64> {
        self.last_call.filter(|_| !self.pending.is_empty())
    }

    pub(super) fn observe(
        &mut self,
        row: ClaudeRecord<'_>,
        end: u64,
        boundaries: &[Edge],
    ) -> Option<u64> {
        use crate::services::claude_tui::activity::events::{TaskResult, task_result};
        let previous = if boundaries.is_empty() {
            None
        } else {
            std::mem::take(self).running()
        };
        match row.kind {
            ClaudeKind::Assistant => {
                self.last_call = None;
                if row.assistant_reply() {
                    for block in row.blocks_of("tool_use") {
                        if let Some(id) = block["id"].as_str().filter(|id| !id.is_empty()) {
                            self.pending.insert(id.to_owned());
                            self.last_call = Some(end);
                        }
                    }
                }
                if self.last_call.is_none() {
                    self.pending.clear();
                }
            }
            _ if row.native_notification()
                || row.raw["attachment"]["commandMode"] == "task-notification" =>
            {
                *self = Self::default()
            }
            ClaudeKind::User => {
                for block in row.blocks_of("tool_result") {
                    let Some(id) = block["tool_use_id"].as_str() else {
                        *self = Self::default();
                        break;
                    };
                    let result = if block["toolUseResult"].is_object() {
                        block
                    } else {
                        row.raw
                    };
                    if task_result(block, result) != TaskResult::Running {
                        self.pending.remove(id);
                    }
                }
            }
            ClaudeKind::Missing
            | ClaudeKind::CompactBoundary
            | ClaudeKind::Refusal
            | ClaudeKind::Result => *self = Self::default(),
            _ => {}
        }
        previous.filter(|_| row.kind == ClaudeKind::User)
    }
}

impl Projection {
    pub(super) fn raw_closing(&self, raw: &terminal::RawWitness) -> Fact {
        let mut fact = Fact::closing(raw.range(), self.closed_as(raw.aborted));
        if raw.aborted {
            fact.interrupted_tool = self.tools.running();
        }
        fact
    }
}

#[derive(Default)]
pub(super) struct BodyIndex {
    by_hash: HashMap<FrameHash, Vec<usize>>,
}

impl BodyIndex {
    pub(super) fn push(&mut self, at: usize, hashes: &Hashes) {
        for hash in hashes.0.iter() {
            self.by_hash.entry(hash.clone()).or_default().push(at);
        }
    }

    pub(super) fn candidates(&self, query: &Hashes) -> Vec<usize> {
        let mut found: Vec<usize> = query
            .0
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

fn exact(record: &Fact) -> Option<&FrameHash> {
    record.receipt.as_ref()?.hashes.0.last()
}

fn replacement(record: &Fact) -> Option<&Hashes> {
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

pub(super) fn same_body(a: &Hashes, b: &Hashes) -> bool {
    b.0.iter().any(|hash| a.0.contains(hash))
}

type MembershipRecorder<'a> = &'a mut dyn FnMut(&Registration, (u64, u64), Option<&str>);

pub(super) fn reduce(
    binding: &SourceBinding,
    (records, closer): (&[Fact], Option<&Fact>),
    registrations: &[Registration],
    through: u64,
    mut membership: Option<MembershipRecorder<'_>>,
) -> Result<Analysis, String> {
    if binding.provider != ShadowProvider::Claude {
        return Ok(Analysis::default());
    }
    let superseding_rows: Vec<_> = records
        .iter()
        .filter_map(|f| {
            let hashes = f.interrupt.as_ref().or_else(|| replacement(f))?;
            Some((f.range, f.row.as_deref()?, hashes))
        })
        .collect();
    let registered: Vec<_> = registrations
        .iter()
        .filter(|r| {
            (r.candidate || terminal::superseding(r, &superseding_rows)) && r.matches(binding)
        })
        .collect();
    let mut frames = BodyIndex::default();
    for (i, registration) in registered.iter().enumerate() {
        frames
            .by_hash
            .entry(registration.frame_hash.as_str().into())
            .or_default()
            .push(i);
    }
    let mut enqueues = BodyIndex::default();
    for (at, fact) in records.iter().enumerate() {
        if let Some(Event::Enqueue(body)) = &fact.event {
            enqueues.push(at, body);
        }
    }
    let unique_enqueue = |owner: usize, body: &Hashes| {
        let start = receipt::source_offset(registered[owner]);
        enqueues
            .candidates(body)
            .into_iter()
            .filter(|&at| records[at].range.0 >= start)
            .take(2)
            .count()
            == 1
    };
    let exact_enqueue = |body: &Hashes, start: u64, owner: usize| {
        enqueues.candidates(body).into_iter().any(|index| {
            let enqueue = &records[index];
            enqueue.range.0 == start
                && enqueue
                    .receipt
                    .as_ref()
                    .is_some_and(|fact| fact.hashes.contains(&registered[owner].exact_frame_hash))
        })
    };
    let mut bodies = BodyIndex::default();
    let mut fifo_head = 0;
    let mut inputs: Vec<Input<'_, &Hashes, FrameHash>> = vec![];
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
            && (!record.notification || replacement(record).is_some())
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
        for boundary in record.boundaries.iter() {
            match boundary {
                Edge::Opened {
                    range,
                    native_turn_id,
                } => {
                    let previous_boundary = std::mem::replace(&mut last_boundary, range.1);
                    let opened = Run {
                        start: range.0,
                        native_id: native_turn_id.clone(),
                    };
                    run = Some(opened.clone());
                    for input in &mut inputs {
                        if input.stage != Stage::Attached {
                            continue;
                        }
                        let Some(owner) = input.owner else { continue };
                        let registration = registered[owner];
                        let Some(pending) = &input.pending else {
                            continue;
                        };
                        let opens_command = input.command
                            && record.event.is_none()
                            && pending.range.0 >= previous_boundary
                            && receipt::source_offset(registration) <= record.range.0
                            && pending
                                .row
                                .as_ref()
                                .is_some_and(|row| registration.receipts.contains(row));
                        if member[owner].is_some()
                            || !(opens_command || accepts_row(registration, record))
                        {
                            continue;
                        }
                        let prompt_matches = record.event.as_ref()
                        .is_some_and(|event| matches!(event, Event::Prompt { hashes: body, .. } if same_body(body, input.body)));
                        member[owner] = Some(Member {
                            absorbed_range: input.absorbed_range,
                            run: opened.clone(),
                            range: if prompt_matches {
                                record.range
                            } else {
                                pending.range
                            },
                            row: if prompt_matches {
                                record.row.clone()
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
                    disposition,
                    partial_refusal,
                } => {
                    if let Some(closing) = &run {
                        for (i, membership) in member.iter().enumerate() {
                            if let Some(owned) = membership
                                && &owned.run == closing
                                && results[i].is_none()
                                && partial_refusal
                                    .as_ref()
                                    .is_none_or(|target| owned.row.as_ref() == Some(target))
                                && !ambiguous[i]
                                && barriers[i].is_none()
                            {
                                let mut proof =
                                    owned.close(registered[i], *range, disposition.clone());
                                let joined = owned
                                    .absorbed_range
                                    .map_or(owned.range.0, |(at, _)| at.min(owned.range.0));
                                proof.stopped_before_generation = *disposition
                                    == Disposition::Cancelled
                                    && partial_refusal.is_none()
                                    && registered[i].ticket.owning_episode.is_none()
                                    && record
                                        .interrupted_tool
                                        .is_some_and(|end| closing.start < end && end <= joined);
                                results[i] = Some(proof);
                            }
                        }
                    }
                    if partial_refusal.is_none() {
                        last_boundary = range.1;
                        if let Some(closing) = run.take() {
                            finish_taken(&mut inputs, closing.start);
                        }
                    }
                }
            }
        }
        let eligible = |i: usize| receipt::source_offset(registered[i]) <= record.range.0;
        let candidate = |body: &Hashes, receipt: bool| {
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
            (candidates.len() == 1).then(|| candidates[0])
        };
        let Some(event) = &record.event else {
            continue;
        };
        match event {
            Event::Enqueue(body) => {
                let owner = candidate(body, false).filter(|&i| unique_enqueue(i, body));
                bodies.push(inputs.len(), body);
                inputs.push(Input {
                    exact: exact(record).map(std::borrow::Cow::Borrowed),
                    body,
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
                while inputs.get(fifo_head).is_some_and(|input| !input.fifo) {
                    fifo_head += 1;
                }
                let mut taken = fifo_head;
                if let Some(next) = records.get(index + 1)
                    && next.range.0 == record.range.1
                    && matches!(next.event, Some(Event::Prompt { .. }))
                    && let Some(body) = exact(next)
                {
                    taken += match_dequeue(
                        &mut inputs[fifo_head..],
                        (body, next.range.1),
                        |owner| accepts_row(registered[owner], next),
                        &registered,
                        &member,
                        &mut results,
                    );
                }
                if let Some(input) = inputs.get_mut(taken) {
                    input.fifo = false;
                    if input.stage == Stage::Waiting {
                        input.stage = Stage::Taken(record.range.0);
                    }
                }
            }
            Event::WithdrawAll => {
                for input in &mut inputs {
                    if matches!(
                        input.stage,
                        Stage::Waiting | Stage::Taken(_) | Stage::Attached
                    ) {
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
                            Stage::Waiting | Stage::Taken(_) | Stage::Attached
                        )
                    })
                    .collect();
                if let [at] = matches.as_slice() {
                    if !delivered
                        && let Some(owner) = inputs[*at].owner
                        && let Some(remove) = &record.receipt
                        && let Some(next) = records.get(index + 1)
                        && let Some(command) = &next.receipt
                        && command.is_command()
                        && exact_enqueue(body, inputs[*at].start, owner)
                        && remove.hashes.contains(&registered[owner].exact_frame_hash)
                        && command.hashes.contains(&registered[owner].exact_frame_hash)
                        && accepts_row(registered[owner], next)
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
                let candidates = bodies.candidates(body);
                let known = !candidates.is_empty();
                let matches =
                    matching_inputs(&mut inputs, candidates, absorption, command, exact(record));
                let at = (matches.len() == 1).then(|| matches[0]);
                let owner = receipt
                    .or_else(|| {
                        at.and_then(|at| inputs[at].owner)
                            .filter(|i| accepts_row(registered[*i], record))
                    })
                    .or_else(|| {
                        if absorption || known {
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
                        && let Some(bound) = inputs[at].owner
                        && eligible(bound)
                        && unique_enqueue(bound, body)
                        && record.absorbed_hashes.as_ref().is_some_and(|hashes| {
                            hashes.contains(&registered[bound].exact_frame_hash)
                        })
                        && exact_enqueue(body, inputs[at].start, bound)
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
                        .is_some_and(|i| !accepts_row(registered[i], record))
                    {
                        continue;
                    }
                    let input = &mut inputs[at];
                    input.command |= command;
                    input.absorbed |= absorption;
                    input.fifo = false;
                    input.pending = Some(PendingMembership {
                        range: record.range,
                        row: record.row.clone(),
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
                    bodies.push(inputs.len(), body);
                    inputs.push(Input {
                        exact: None,
                        body,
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
                            row: record.row.clone(),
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
    let running = (member.iter().enumerate())
        .filter(|(i, _)| results[*i].is_none() && !ambiguous[*i] && barriers[*i].is_none())
        .filter_map(|(i, owned)| {
            let owned = owned.as_ref()?;
            let row = owned.row.as_ref()?;
            let confirmed = registered[i].candidate && registered[i].receipts.contains(row);
            (confirmed && run.as_ref() == Some(&owned.run)).then(|| Running {
                namespace: registered[i].namespace.clone(),
                ticket: registered[i].ticket.clone(),
                run: owned.run.start,
                range: (owned.range.1, through),
            })
        })
        .collect();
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
    Ok(Analysis {
        evidence,
        running,
        barriers,
    })
}
