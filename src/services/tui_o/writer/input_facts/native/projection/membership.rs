//! Which registered inputs each native run holds, read off the evidence reduction's own
//! ticket-to-run membership so reply anchors bind exactly where receipts and evidence do.

use super::*;
use crate::services::tui_o::writer::reply_anchor::{RunAnchor, anchor_of};

impl Projection {
    pub(super) fn assign_transcript_ranges(
        &self,
        registrations: &[Registration],
        raw: Option<&terminal::RawWitness>,
        evidence: &mut [Evidence],
    ) -> Result<(), String> {
        let eligible = |e: &Evidence| {
            e.disposition == Disposition::Executed
                && e.run.is_some()
                && e.ticket.owning_episode.is_none()
                && e.ticket.key.primary().is_some_and(
                    crate::services::tui_input::input_key::is_real_discord_message_id_value,
                )
        };
        if !evidence.iter().any(eligible) {
            return Ok(());
        }
        let mut all = registrations.to_vec();
        for reg in &mut all {
            if !reg.candidate && !reg.not_sent && !reg.receipts.is_empty() {
                std::sync::Arc::make_mut(reg).candidate = true;
            }
        }
        let mut closed = self.analyze_closed(&all, raw)?;
        closed.evidence.retain(|p| {
            p.membership_row.as_ref().is_some_and(|row| {
                all.iter().any(|r| {
                    r.namespace == p.namespace && r.ticket == p.ticket && r.receipts.contains(row)
                })
            })
        });
        for e in evidence.iter_mut().filter(|e| eligible(e)) {
            let peers = closed.evidence.iter().filter(|p| {
                p.namespace == e.namespace
                    && p.run == e.run
                    && p.closer_range == e.closer_range
                    && p.disposition == Disposition::Executed
                    && p.ticket.source.as_ref().map(|s| &s.target)
                        == e.ticket.source.as_ref().map(|s| &s.target)
            });
            if !peers
                .clone()
                .any(|p| p.ticket == e.ticket && p.membership_row == e.membership_row)
                || peers
                    .clone()
                    .any(|p| p.ticket.owning_episode.is_some() && p.range.0 <= e.range.0)
            {
                continue;
            }
            e.transcript_end = Some(
                peers
                    .filter_map(|p| p.membership_range)
                    .map(|r| r.0)
                    .filter(|start| *start >= e.range.0)
                    .min()
                    .unwrap_or(e.range.1),
            );
        }
        Ok(())
    }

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
        reduce(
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
                && run.pieces.last().is_some_and(|piece| piece.1);
            if ours || (fact.typed && inside && run.start < at && !covered) {
                run.pieces.push((at.max(run.start), ours));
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
