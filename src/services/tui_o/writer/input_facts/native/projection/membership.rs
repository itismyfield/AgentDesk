use super::*;
use crate::services::tui_o::writer::reply_anchor::{PieceOwner, RunAnchor, anchor_of};

fn codex_runs(
    openers: &std::collections::HashMap<u64, u64>,
    analysis: &Analysis,
) -> Vec<RunAnchor> {
    let ended = analysis.evidence.iter().filter_map(|e| {
        let run = e.run.as_ref()?;
        Some((run.start, Some(e.range.1), e.range.0, &e.ticket))
    });
    let open = analysis
        .running
        .iter()
        .map(|r| (r.run, None, r.range.0, &r.ticket));
    let mut runs: Vec<RunAnchor> = Vec::new();
    for (start, end, at, ticket) in ended.chain(open) {
        if runs.last().is_none_or(|run| run.start != start) {
            runs.push(RunAnchor {
                start,
                end,
                ..Default::default()
            });
        }
        let (Some(run), Some(anchor)) = (runs.last_mut(), anchor_of(ticket)) else {
            continue;
        };
        run.merged |= ticket.key.messages() != [Some(anchor)];
        if openers.get(&start) == Some(&at) {
            run.opener = Some(anchor);
        } else {
            run.joined.push((anchor, at));
        }
    }
    runs
}

fn split_executions(runs: &mut Vec<RunAnchor>, members: &[(String, Ticket, Option<u64>)]) {
    let mut placed: Vec<_> = members
        .iter()
        .filter_map(|(_, ticket, at)| {
            let source = ticket.source.as_ref()?;
            Some(((*at)?, source.target["execution_nonce"].as_str()?))
        })
        .collect();
    placed.sort_unstable();
    for pair in placed.windows(2) {
        let [(before, old), (at, new)] = *pair else {
            continue;
        };
        let shared = |run: &RunAnchor| run.start <= before && run.end.is_none_or(|end| at < end);
        if old != new
            && before < at
            && let Some(index) = runs.iter().rposition(shared)
        {
            let end = runs[index].end.replace(at);
            let next = RunAnchor {
                end,
                ..RunAnchor::opened(at)
            };
            runs.insert(index + 1, next);
        }
    }
}

impl Projection {
    pub(super) fn confirm_receipts(
        &self,
        registrations: &[Registration],
        receipts: &mut Vec<MembershipReceipt>,
    ) {
        if receipts.is_empty() {
            return;
        }
        let mut baseline = registrations.to_vec();
        for r in &mut baseline {
            if r.candidate || r.barrier.is_some() {
                let r = std::sync::Arc::make_mut(r);
                r.candidate = false;
                r.barrier = None;
            }
        }
        receipts.retain(|receipt| {
            let (namespace, ticket) = receipt.identity();
            let (kind, row, range, _) = receipt.record();
            let mut scoped = baseline.clone();
            for r in scoped
                .iter_mut()
                .filter(|r| r.namespace == namespace && r.ticket == *ticket)
            {
                let r = std::sync::Arc::make_mut(r);
                r.candidate = true;
                r.receipts.clear();
            }
            let mut matched = false;
            let confirmed = reduce(
                &self.binding,
                (&self.facts, None),
                &scoped,
                None,
                Some(&mut |registration, admitted_range, admitted_row| {
                    matched |= registration.namespace == namespace
                        && registration.ticket == *ticket
                        && admitted_range == range
                        && admitted_row == Some(row);
                }),
            )
            .is_ok()
                && matched;
            if !confirmed {
                let note = format!("{kind} row {row} at {}", range.0);
                receipt_note::held(ticket.channel_id, (Some(ticket), 0), "unconfirmed", &note);
            }
            confirmed
        });
    }

    pub(crate) fn memberships(
        &self,
        registrations: &[Registration],
    ) -> Result<Vec<RunAnchor>, String> {
        let mut scoped = registrations.to_vec();
        for registration in &mut scoped {
            if !registration.candidate || registration.barrier.is_some() {
                let registration = std::sync::Arc::make_mut(registration);
                registration.candidate = true;
                registration.barrier = None;
            }
        }
        let receipts: Vec<_> = self
            .facts
            .iter()
            .filter_map(|f| f.receipt.as_deref())
            .collect();
        let mut members: Vec<(String, Ticket, Option<u64>)> = Vec::new();
        let mut ticketed = std::collections::HashSet::new();
        let absorptions: std::collections::HashSet<(u64, u64)> = self
            .facts
            .iter()
            .filter(|f| matches!(f.event, Some(Event::Absorbed(_))))
            .map(|f| f.range)
            .collect();
        let absorbed = |range: (u64, u64)| absorptions.contains(&range);
        let mut analysis = reduce(
            &self.binding,
            (&self.facts, None),
            &scoped,
            Some(self.through),
            Some(&mut |registration, range, row| {
                ticketed.insert(range.0);
                let known = members.iter().any(|(namespace, ticket, _)| {
                    *namespace == registration.namespace && *ticket == registration.ticket
                });
                let evidence = row.is_some() || absorbed(range);
                if !known && evidence && super::super::receipt::exact(&receipts, registration, row)
                {
                    let at = (row.is_some() || !receipt::repeated(&receipts, registration))
                        .then_some(range.0);
                    let key = (registration.namespace.clone(), registration.ticket.clone());
                    members.push((key.0, key.1, at));
                }
            }),
        )?;
        let mut runs: Vec<RunAnchor> = Vec::new();
        for edge in self.facts.iter().flat_map(|fact| fact.boundaries.iter()) {
            match edge {
                Edge::Opened { range, .. } => runs.push(RunAnchor::opened(range.0)),
                Edge::Closed {
                    partial_refusal: Some(_),
                    ..
                } => {}
                Edge::Closed { range, .. } => {
                    if let Some(run) = runs.last_mut().filter(|run| run.end.is_none()) {
                        run.end = Some(range.1);
                    }
                }
            }
        }
        split_executions(&mut runs, &members);
        let known: std::collections::HashSet<&String> =
            registrations.iter().flat_map(|r| &r.receipts).collect();
        for fact in &self.facts {
            let at = fact.range.0;
            let ours =
                ticketed.contains(&at) || fact.row.as_ref().is_some_and(|row| known.contains(row));
            let next = runs.partition_point(|run| run.start <= at);
            let inside = next > 0 && runs[next - 1].end.is_none_or(|end| at < end);
            let Some(run) = runs.get_mut(next - usize::from(inside)) else {
                continue;
            };
            let covered = matches!(fact.event, Some(Event::Human(_)))
                && matches!(run.pieces.last(), Some((_, PieceOwner::Registered)));
            if ours || (fact.typed && inside && run.start < at && !covered) {
                run.pieces.push((
                    at.max(run.start),
                    if ours {
                        PieceOwner::Registered
                    } else {
                        PieceOwner::Direct
                    },
                ));
            }
        }
        if self.binding.provider == ShadowProvider::Codex {
            analysis = self
                .rollout
                .analyze(&self.binding, &scoped, self.through, false);
            runs = codex_runs(&self.rollout.openers(), &analysis);
        }
        let mut executed = analysis.evidence;
        executed.retain(|e| {
            e.disposition.ran()
                && e.membership_row.as_ref().is_some_and(|row| {
                    scoped.iter().any(|r| {
                        r.namespace == e.namespace
                            && r.ticket == e.ticket
                            && r.receipts.contains(row)
                    })
                })
        });
        for e in &executed {
            let (Some(run), Some((start, _)), Some(row)) =
                (&e.run, e.membership_range, &e.membership_row)
            else {
                continue;
            };
            let at = start.max(run.start);
            let within = |r: &&mut RunAnchor| (run.start..=at).contains(&r.start);
            let Some(anchor) = runs.iter_mut().rfind(within) else {
                continue;
            };
            if self.binding.provider == ShadowProvider::Codex {
                anchor.pieces.push((start, PieceOwner::Registered));
            }
            let Some(message) = e.ticket.key.primary().filter(|id| {
                crate::services::tui_input::input_key::is_real_discord_message_id_value(*id)
            }) else {
                continue;
            };
            if executed.iter().any(|p| {
                p.run == e.run
                    && p.closer_range == e.closer_range
                    && p.namespace == e.namespace
                    && p.ticket.key.same_target(&e.ticket.key)
                    && p.ticket.owning_episode.is_some()
                    && p.range.0 <= e.range.0
            }) {
                continue;
            }
            if let Some(piece) = anchor.pieces.iter_mut().rev().find(|p| p.0 == at) {
                piece.1 = PieceOwner::Discord(
                    message,
                    row.clone(),
                    e.ticket.key.nonce().unwrap_or_default().to_owned(),
                    start,
                );
            }
        }
        for (_, ticket, at) in members {
            let (Some(at), Some(anchor)) = (at, anchor_of(&ticket)) else {
                continue;
            };
            let index = runs
                .iter()
                .position(|run| run.start == at)
                .or_else(|| {
                    runs.iter()
                        .rposition(|run| run.start < at && run.end.is_none_or(|end| at < end))
                })
                .or_else(|| runs.iter().position(|run| run.start > at));
            let Some(index) = index else { continue };
            let run = &mut runs[index];
            run.merged |= ticket.key.messages() != [Some(anchor)];
            let opener = run.start >= at;
            if opener && run.opener.is_none() && !run.contested {
                run.opener = Some(anchor);
            } else if opener {
                run.contested = true;
                run.opener = None;
            } else if !run.joined.iter().any(|(j, _)| *j == anchor) {
                run.joined.push((anchor, at));
            }
        }
        Ok(runs)
    }
}
