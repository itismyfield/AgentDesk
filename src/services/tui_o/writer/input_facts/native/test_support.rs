//! The reference fold the native-input tests and upper-crate finalizer tests compare against (KRX-TS).
//! The unit tests in `tests` import it from here.

use super::super::dequeue_text;
use super::enqueued::{Input, Stage, finish_taken, match_dequeue, matching_inputs, settle_removed};
use super::*;
use crate::services::agent_protocol::claude_record::{ClaudeKind, ClaudeRecord};

impl Evidence {
    pub fn completed_for_test(
        namespace: String,
        ticket: Ticket,
        start: u64,
        (opening_end, closer_start, end): (u64, u64, u64),
        membership_row: String,
        disposition: Disposition,
    ) -> Self {
        Self {
            namespace,
            ticket,
            run: Some(Run {
                start,
                native_id: None,
            }),
            range: (opening_end, end),
            absorbed_range: None,
            membership_range: Some((0, opening_end)),
            membership_row: Some(membership_row),
            closer_range: Some((closer_start, end)),
            disposition,
            supersedes: None,
            raw: None,
        }
    }
}

impl Input<'_, Option<String>> {
    fn holds(&self, body: &str) -> bool {
        self.body
            .as_deref()
            .is_some_and(|queued| same_body(queued, body))
    }
}

fn same_body(a: &str, b: &str) -> bool {
    let hashes = frame_hashes(a);
    frame_hashes(b).iter().any(|hash| hashes.contains(hash))
}

pub(in crate::services::tui_o::writer::input_facts) fn fold(
    binding: &SourceBinding,
    records: &[Record],
    registrations: &[Registration],
    through: u64,
) -> Result<Vec<Evidence>, String> {
    analyze_batch(binding, records, registrations, through).map(|a| a.evidence)
}

fn first_reply_after(records: &[Record], index: usize) -> Option<usize> {
    if !ClaudeRecord::new(&records[index].value).root_prompt() {
        return None;
    }
    for (at, next) in records.iter().enumerate().skip(index + 1) {
        let row = ClaudeRecord::new(&next.value);
        if row.assistant_reply() || row.kind == ClaudeKind::TurnDuration {
            return Some(at);
        }
        if !next.boundaries.is_empty() {
            break;
        }
    }
    None
}

pub(crate) fn analyze_batch(
    binding: &SourceBinding,
    records: &[Record],
    registrations: &[Registration],
    through: u64,
) -> Result<Analysis, String> {
    if binding.provider != super::ShadowProvider::Claude {
        return Ok(Analysis::default());
    }
    let registered: Vec<_> = registrations
        .iter()
        .filter(|r| r.candidate && r.matches(binding))
        .collect();
    let mut inputs: Vec<Input<'_, Option<String>>> = vec![];
    let mut run: Option<Run> = None;
    let mut last_boundary = 0;
    let mut member: Vec<Option<Member>> = vec![None; registered.len()];
    let mut results: Vec<Option<Evidence>> = vec![None; registered.len()];
    let mut ambiguous = vec![false; registered.len()];
    let mut barriers = vec![None; registered.len()];
    let mut unmatched_dequeue = false;
    let mut first_reply = None;
    let mut failure = false;
    for (index, record) in records.iter().enumerate() {
        let row = ClaudeRecord::new(&record.value);
        let failed = failure;
        if !record.boundaries.is_empty()
            || matches!(row.kind, ClaudeKind::User | ClaudeKind::Assistant)
        {
            failure = row.failed_reply(&binding.source.session_id);
        }
        let answered = first_reply.is_some_and(|at| index < at)
            && row.prompt_id().is_some()
            && record.boundaries.is_empty();
        if let Some(QueueRecord::Prompt(body)) = classify_queued_record(&record.value)
            && record.value["isMeta"] != true
            && record.value["isCompactSummary"] != true
            && (!row.native_notification() || answered)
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
                        (
                            record.range,
                            record.value["uuid"].as_str(),
                            &frame_hashes(&body),
                        ),
                    ) {
                        Ok(Some(barrier)) => {
                            if answered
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
        if record.value["sessionId"]
            .as_str()
            .is_some_and(|sid| sid != binding.source.session_id)
        {
            return Err("native record belongs to another source".into());
        }
        for boundary in &record.boundaries {
            match boundary {
                Ordered::Opened {
                    range,
                    native_turn_id,
                } => {
                    if row.refusal() {
                        continue;
                    }
                    first_reply = first_reply_after(records, index);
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
                            && record.value["type"] == "assistant"
                            && pending.range.0 >= previous_boundary
                            && pending
                                .row
                                .as_ref()
                                .is_some_and(|row| registration.receipts.contains(row));
                        if member[owner].is_some()
                            || !(opens_command || accepts_row(registration, &record.value))
                        {
                            continue;
                        }
                        let prompt_matches = classify_queued_record(&record.value)
                            .is_some_and(|event| matches!(event, QueueRecord::Prompt(body) if input.holds(&body)));
                        member[owner] = Some(Member {
                            absorbed_range: input.absorbed_range,
                            run: opened.clone(),
                            range: if prompt_matches {
                                record.range
                            } else {
                                pending.range
                            },
                            row: if prompt_matches {
                                record.value["uuid"].as_str().map(str::to_string)
                            } else {
                                pending.row.clone()
                            },
                        });
                        input.stage = Stage::Running;
                        opened_members.push(owner);
                    }
                }
                Ordered::Closed { range, aborted, .. } => {
                    last_boundary = range.1;
                    if let Some(closing) = run.take() {
                        finish_taken(&mut inputs, closing.start);
                        for (i, membership) in member.iter().enumerate() {
                            if let Some(owned) = membership
                                && owned.run == closing
                                && results[i].is_none()
                                && !ambiguous[i]
                                && barriers[i].is_none()
                            {
                                let disposition = match (*aborted, failed) {
                                    (true, _) => Disposition::Cancelled,
                                    (false, true) => Disposition::Failed,
                                    (false, false) => Disposition::Executed,
                                };
                                results[i] = Some(owned.close(registered[i], *range, disposition));
                            }
                        }
                    }
                }
                Ordered::Input { .. } => {}
            }
        }
        let eligible = |i: usize| {
            registered[i]
                .ticket
                .source
                .as_ref()
                .is_some_and(|s| s.offset <= record.range.0)
        };
        let candidate = |body: &str, receipt: bool| {
            let candidates: Vec<_> = registered
                .iter()
                .enumerate()
                .filter(|(i, r)| {
                    eligible(*i)
                        && frame_hashes(body).contains(&r.frame_hash)
                        && (!receipt
                            || record.value["uuid"]
                                .as_str()
                                .is_some_and(|uuid| r.receipts.iter().any(|known| known == uuid)))
                })
                .map(|(i, _)| i)
                .collect();
            (candidates.len() == 1).then(|| candidates[0])
        };
        let Some(event) = classify_queued_record(&record.value) else {
            continue;
        };
        match event {
            QueueRecord::Enqueue(body) => {
                let owner = body.as_deref().and_then(|body| candidate(body, false).filter(|i| {
                    records.iter().filter(|r| r.range.0 >= registered[*i].ticket.source.as_ref().map_or(u64::MAX, |s| s.offset))
                        .filter(|r| matches!(classify_queued_record(&r.value), Some(QueueRecord::Enqueue(Some(ref b))) if same_body(b, body))).count() == 1
                }));
                inputs.push(Input {
                    exact: dequeue_text(&record.value).map(Into::into),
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
            QueueRecord::Dequeue => {
                if let Some(head) = inputs.iter().position(|i| i.fifo) {
                    let mut taken = head;
                    if let Some(next) = records.get(index + 1)
                        && next.range.0 == record.range.1
                        && next.value["type"] == "user"
                        && let Some(body) = dequeue_text(&next.value)
                    {
                        taken += match_dequeue(
                            &mut inputs[head..],
                            (&body, next.range.1),
                            |owner| accepts_row(registered[owner], &next.value),
                            &registered,
                            &member,
                            &mut results,
                        );
                    }
                    let input = &mut inputs[taken];
                    input.fifo = false;
                    if input.stage == Stage::Waiting {
                        input.stage = Stage::Taken(record.range.0);
                    }
                } else {
                    unmatched_dequeue = true;
                }
            }
            QueueRecord::WithdrawAll => {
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
            QueueRecord::Withdraw(body) | QueueRecord::Delivered(body) => {
                let delivered = matches!(
                    classify_queued_record(&record.value),
                    Some(QueueRecord::Delivered(_))
                );
                let matches: Vec<_> = inputs
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| {
                        i.holds(&body)
                            && matches!(i.stage, Stage::Waiting | Stage::Taken(_) | Stage::Attached)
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
            QueueRecord::Absorbed(body)
            | QueueRecord::Human(body)
            | QueueRecord::Command(body)
            | QueueRecord::Prompt(body) => {
                let kind = classify_queued_record(&record.value);
                let absorption = matches!(kind, Some(QueueRecord::Absorbed(_)));
                let command = matches!(kind, Some(QueueRecord::Human(_) | QueueRecord::Command(_)));
                let receipt = candidate(&body, true);
                if receipt.is_none()
                    && (matches!(kind, Some(QueueRecord::Command(_)))
                        || record.value["isMeta"] == true
                        || record.value["isCompactSummary"] == true)
                {
                    continue;
                }
                let prompt = dequeue_text(&record.value);
                let hits = inputs
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| i.holds(&body))
                    .map(|(at, _)| at)
                    .collect();
                let matches =
                    matching_inputs(&mut inputs, hits, absorption, command, prompt.as_deref());
                let at = (matches.len() == 1).then(|| matches[0]);
                let owner = receipt
                    .or_else(|| {
                        at.and_then(|at| inputs[at].owner)
                            .filter(|i| accepts_row(registered[*i], &record.value))
                    })
                    .or_else(|| {
                        (matches.is_empty()
                            && !absorption
                            && !unmatched_dequeue
                            && !inputs.iter().any(|input| input.holds(&body)))
                        .then(|| {
                            candidate(&body, false).filter(|i| registered[*i].receipts.is_empty())
                        })
                        .flatten()
                    });
                if let Some(at) = at {
                    if let Some(bound) = inputs[at].owner
                        && eligible(bound)
                        && removes_exact_frame(registered[bound], &record.value)
                        && records.iter().any(|r| {
                            r.range.0 == inputs[at].start
                                && enqueues_exact_frame(registered[bound], &r.value)
                        })
                    {
                        inputs[at].absorbed = true;
                        inputs[at].absorbed_range = Some(record.range);
                        if let Some(owned) = member[bound].as_mut()
                            && run.as_ref() == Some(&owned.run)
                        {
                            owned.absorbed_range = Some(record.range);
                        }
                    }
                    if inputs[at]
                        .owner
                        .is_some_and(|i| !accepts_row(registered[i], &record.value))
                    {
                        continue;
                    }
                    let input = &mut inputs[at];
                    input.command |= command;
                    input.absorbed |= absorption;
                    input.fifo = false;
                    input.pending = Some(PendingMembership {
                        range: record.range,
                        row: record.value["uuid"].as_str().map(str::to_string),
                    });
                    input.stage = if run.is_some() {
                        Stage::Running
                    } else {
                        Stage::Attached
                    };
                } else if let Some(owner) = receipt
                    && matches!(kind, Some(QueueRecord::Human(_)))
                    && matches.is_empty()
                    && run.is_none()
                {
                    inputs.push(Input {
                        exact: None,
                        body: Some(body.clone()),
                        owner: Some(owner),
                        start: record.range.0,
                        stage: Stage::Attached,
                        fifo: false,
                        command: true,
                        absorbed: false,
                        absorbed_range: None,
                        pending: Some(PendingMembership {
                            range: record.range,
                            row: record.value["uuid"].as_str().map(str::to_string),
                        }),
                    });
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
                            absorbed_range: at
                                .filter(|&at| inputs[at].owner == Some(owner))
                                .and_then(|at| inputs[at].absorbed_range),
                            run: current.clone(),
                            range: record.range,
                            row: record.value["uuid"].as_str().map(str::to_string),
                        });
                    }
                }
            }
        }
    }
    let fingerprint = registrations_fingerprint(registrations)?;
    for proof in barriers.iter_mut().flatten() {
        proof.through = through;
        proof.registrations_fingerprint.clone_from(&fingerprint);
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
    Ok(Analysis {
        evidence,
        running,
        barriers: barriers.into_iter().flatten().collect(),
    })
}

fn exact_frame(registration: &Registration, value: &Value) -> bool {
    value["isMeta"] != true
        && value["isSidechain"] != true
        && exact_body(&value["content"]).is_some_and(|body| {
            receipt::exact_hashes(&body).contains(&registration.exact_frame_hash)
        })
}

fn removes_exact_frame(registration: &Registration, value: &Value) -> bool {
    matches!(
        classify_queued_record(value),
        Some(QueueRecord::Absorbed(_))
    ) && exact_frame(registration, value)
}

fn enqueues_exact_frame(registration: &Registration, value: &Value) -> bool {
    matches!(classify_queued_record(value), Some(QueueRecord::Enqueue(_)))
        && value["isCompactSummary"] != true
        && exact_frame(registration, value)
}

fn accepts_row(registration: &Registration, value: &Value) -> bool {
    registration.receipts.is_empty()
        || value["uuid"]
            .as_str()
            .is_some_and(|uuid| registration.receipts.iter().any(|known| known == uuid))
}
