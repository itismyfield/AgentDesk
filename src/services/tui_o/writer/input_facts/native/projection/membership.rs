//! Which registered inputs each native run holds, read off the evidence reduction's own
//! ticket-to-run membership so reply anchors bind exactly where receipts and evidence do.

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
        if openers.get(&start) == Some(&at) {
            run.opener = Some(anchor);
        } else {
            run.joined.push((anchor, at));
        }
    }
    runs
}

impl Projection {
    /// Every run so far with its opener and joined anchors, as the reduction's uniqueness rules
    /// place them; a member needs exact evidence, and a repeated body binds nothing.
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
            .filter_map(|f| f.receipt.as_ref())
            .collect();
        let mut members: Vec<(String, Ticket, Option<u64>)> = Vec::new();
        let mut ticketed = std::collections::HashSet::new();
        // A membership without a row id is evidence only when its record is the absorption.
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
            self.through,
            Some(&mut |registration, range, row| {
                ticketed.insert(range.0);
                let known = members.iter().any(|(namespace, ticket, _)| {
                    *namespace == registration.namespace && *ticket == registration.ticket
                });
                // Only exact evidence names an anchor; a trimmed class-hash match is a guess.
                let evidence = row.is_some() || absorbed(range);
                if !known && evidence && super::super::receipt::exact(&receipts, registration, row)
                {
                    // The same exact body twice after the offset is no single row.
                    let at = (!super::super::receipt::repeated(&receipts, registration))
                        .then_some(range.0);
                    let key = (registration.namespace.clone(), registration.ticket.clone());
                    members.push((key.0, key.1, at));
                }
            }),
            None,
        )?;
        let mut runs: Vec<RunAnchor> = Vec::new();
        for edge in self.facts.iter().flat_map(|fact| &fact.boundaries) {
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
            analysis = self.rollout.analyze(&self.binding, &scoped, self.through);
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
            if self.binding.provider == ShadowProvider::Codex
                && let Some(anchor) = runs.iter_mut().find(|r| r.start == run.start)
            {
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
            if let Some(anchor) = runs.iter_mut().find(|r| r.start == run.start)
                && let Some(piece) = anchor
                    .pieces
                    .iter_mut()
                    .rev()
                    .find(|p| p.0 == start.max(run.start))
            {
                piece.1 = PieceOwner::Discord(
                    message,
                    row.clone(),
                    e.ticket.key.nonce().unwrap_or_default().to_owned(),
                    start,
                );
            }
        }
        let mut placed: Vec<(usize, bool, u64, u64)> = Vec::new();
        for (_, ticket, at) in &members {
            let (Some(at), Some(anchor)) = (at, anchor_of(ticket)) else {
                continue;
            };
            // A record that opens a run is its opener; a later record inside an open run joined it.
            let place = match runs.iter().position(|run| run.start == *at) {
                Some(index) => Some((index, true)),
                None => match runs
                    .iter()
                    .rposition(|run| run.start < *at && run.end.is_none_or(|end| *at < end))
                {
                    Some(index) => Some((index, false)),
                    None => runs
                        .iter()
                        .position(|run| run.start > *at)
                        .map(|i| (i, true)),
                },
            };
            if let Some((index, opener)) = place {
                placed.push((index, opener, anchor, *at));
            }
        }
        for (index, opener, anchor, at) in placed {
            let run = &mut runs[index];
            if opener && run.opener.is_none() && !run.contested {
                run.opener = Some(anchor);
            } else if opener {
                // Two openers for one run leave it without one rather than guess.
                run.contested = true;
                run.opener = None;
            } else if !run.joined.iter().any(|(j, _)| *j == anchor) {
                run.joined.push((anchor, at));
            }
        }
        Ok(runs)
    }
}
