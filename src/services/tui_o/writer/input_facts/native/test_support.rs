//! The reference fold the native-input tests and upper-crate finalizer tests compare against (KRX-TS).
//! The unit tests in `tests` import it from here.

use super::*;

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
                classifier_task: false,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Waiting,
    Taken,
    Attached,
    Running,
    Removed,
}
struct Input {
    body: Option<String>,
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

impl Input {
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
    let mut inputs: Vec<Input> = vec![];
    let mut run: Option<Run> = None;
    let mut last_boundary = 0;
    let mut member: Vec<Option<Member>> = vec![None; registered.len()];
    let mut results: Vec<Option<Evidence>> = vec![None; registered.len()];
    let mut ambiguous = vec![false; registered.len()];
    let mut barriers = vec![None; registered.len()];
    let mut unmatched_dequeue = false;
    for record in records {
        if let Some(QueueRecord::Prompt(body)) = classify_queued_record(&record.value)
            && record.value["isMeta"] != true
            && record.value["isCompactSummary"] != true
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
                        Ok(Some(barrier)) => barriers[i] = Some(barrier),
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
                    let previous_boundary = std::mem::replace(&mut last_boundary, range.1);
                    let opened = Run {
                        start: range.0,
                        native_id: native_turn_id.clone(),
                        classifier_task: false,
                    };
                    run = Some(opened.clone());
                    for input in &mut inputs {
                        if !matches!(input.stage, Stage::Taken | Stage::Attached) {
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
                                    absorbed_range: owned.absorbed_range,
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
            if candidates.len() == 1 {
                candidates.first().copied()
            } else {
                None
            }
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
            QueueRecord::WithdrawAll => {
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
                let matches: Vec<_> = inputs
                    .iter()
                    .enumerate()
                    .filter(|(_, i)| {
                        i.holds(&body)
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
    Ok(Analysis {
        evidence: results
            .into_iter()
            .enumerate()
            .filter_map(|(i, r)| {
                (!ambiguous[i] && barriers[i].is_none())
                    .then_some(r)
                    .flatten()
            })
            .collect(),
        barriers: barriers
            .into_iter()
            .flatten()
            .map(|mut proof| {
                proof.through = through;
                proof.registrations_fingerprint = fingerprint.clone();
                proof
            })
            .collect(),
    })
}

fn exact_frame(registration: &Registration, value: &Value) -> bool {
    value["isMeta"] != true
        && value["isSidechain"] != true
        && receipt::exact_body(&value["content"]).is_some_and(|body| {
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
