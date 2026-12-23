//! Which registered inputs each native run holds, read off the evidence reduction's own
//! ticket-to-run membership so reply anchors bind exactly where receipts and evidence do.

use super::*;
use crate::services::tui_o::writer::reply_anchor::{RunAnchor, anchor_of};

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
        let mut ticketed: Vec<u64> = Vec::new();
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
                ticketed.push(range.0);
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
        let receipted = |row: &String| registrations.iter().any(|r| r.receipts.contains(row));
        let openers = self.facts.iter().filter(|f| !f.boundaries.is_empty());
        ticketed.extend(
            openers
                .filter(|f| f.row.as_ref().is_some_and(receipted))
                .map(|f| f.range.0),
        );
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
        let place = |runs: &[RunAnchor], at: u64| {
            if let Some(index) = runs.iter().position(|run| run.start == at) {
                return Some((index, true));
            }
            runs.iter()
                .rposition(|run| run.start < at && run.end.is_none_or(|end| at < end))
                .map(|index| (index, false))
                .or_else(|| Some((runs.iter().position(|run| run.start > at)?, true)))
        };
        for at in ticketed {
            if let Some((index, _)) = place(&runs, at) {
                let run = &mut runs[index];
                let at = at.max(run.start);
                run.ticketed = Some(run.ticketed.map_or(at, |first| first.min(at)));
            }
        }
        let mut placed: Vec<(usize, bool, u64, u64)> = Vec::new();
        for (_, ticket, at) in &members {
            let (Some(at), Some(anchor)) = (at, anchor_of(ticket)) else {
                continue;
            };
            if let Some((index, opener)) = place(&runs, *at) {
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
