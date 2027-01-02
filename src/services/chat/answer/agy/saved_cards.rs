use crate::services::agy_acp::relay::output::{COMPLETION_ORDINAL, TurnOutput};
use crate::services::tui_o::store::agy_delivery::{Card, CardImage};
use crate::services::tui_o::store::tool_card_switch::Level;

#[derive(Clone, Copy, Default)]
pub(super) struct Shift {
    pub from: usize,
    pub through: usize,
    by: isize,
    lines: usize,
}

impl Shift {
    pub(super) fn slot(&self, ordinal: usize) -> usize {
        ordinal.saturating_add_signed(self.by)
    }

    pub(super) fn crossed(&self, first: usize, next: usize) -> bool {
        first < self.from && next >= self.from
    }

    pub(super) fn line_sent(&mut self, at: usize) -> bool {
        if at == self.from && self.lines > 0 {
            self.lines -= 1;
            return true;
        }
        at < self.from
    }

    pub(super) fn find(saved: &[Card], output: &TurnOutput, level: Level) -> Option<Self> {
        let mut cards: Vec<_> = saved
            .iter()
            .filter(|card| card.ordinal < COMPLETION_ORDINAL)
            .filter(|card| card.speech() || card.piece == 0)
            .collect();
        cards.sort_by_key(|card| (card.ordinal, !card.speech()));
        let mut shift = Self::default();
        let mut moved = false;
        let mut covered = 0;
        for card in cards {
            let offset = card.body_offset;
            let start = output.activity.partition_point(|(at, _)| *at < offset);
            let end = output.activity.partition_point(|(at, _)| *at <= offset);
            shift.through = shift.through.max(offset);
            if card.speech() {
                if shift.from != start {
                    shift.lines = 0;
                }
                shift.from = start;
                covered = start;
                moved |= shift.slot(start) != card.ordinal;
                shift.by = distance(start, card.ordinal);
                continue;
            }
            let start = start.max(shift.from).min(end);
            let expected = card
                .ordinal
                .saturating_add_signed(-shift.by)
                .clamp(start, end);
            let span = card.activity_end.unwrap_or(card.ordinal) - card.ordinal;
            let text = saved_text(card);
            let shown = |ordinal| output.activity_text(ordinal, level);
            let held = (expected..=expected + span)
                .take_while(|at| *at < end)
                .any(|at| shown(at).is_some_and(|new| same(card, text, &new)));
            let found = if held {
                Some(expected)
            } else {
                (start..end)
                    .filter(|at| !output.continues_thought(*at))
                    .filter(|at| shown(*at).is_some_and(|new| exact(text, &new)))
                    .min_by_key(|at| at.abs_diff(expected))
            }
            .or_else(|| {
                let slot = card.ordinal.checked_add_signed(-shift.by)?;
                let len = output.activity.len();
                (slot >= shift.from
                    && (slot..=slot + span)
                        .take_while(|at| *at < len)
                        .any(|at| shown(at).is_some_and(|new| same(card, text, &new))))
                .then_some(slot)
            });
            let alike = || shown(expected).is_some_and(|new| icon(&new) == icon(text));
            let at = match found {
                Some(at) => at,
                None if expected < end && alike() => {
                    moved = true;
                    expected
                }
                None => {
                    moved = true;
                    shift.lines = if shift.from == expected {
                        shift.lines + 1
                    } else {
                        1
                    };
                    shift.from = expected;
                    covered = expected;
                    shift.by = distance(expected, card.ordinal) + 1;
                    continue;
                }
            };
            let limit = output
                .activity
                .partition_point(|(pos, _)| *pos <= output.activity[at].0);
            moved |= shift.slot(at) != card.ordinal;
            shift.by = distance(at, card.ordinal);
            shift.from = (at + span + 1).min(limit);
            covered = (shift.from..limit)
                .find(|next| !output.continues_thought(*next))
                .unwrap_or(limit);
            shift.lines = 0;
        }
        shift.from = covered;
        moved.then_some(shift)
    }
}

fn saved_text(card: &Card) -> &str {
    card.pending
        .as_ref()
        .filter(|_| card.payload.is_empty())
        .map_or(card.payload.as_str(), |write| &write.payload)
}

pub(super) fn same_card(card: &Card, new: &str, image: Option<&CardImage>) -> bool {
    if card.image.as_ref().map(|item| item.key.as_str()) != image.map(|item| item.key.as_str()) {
        return false;
    }
    let saved = saved_text(card);
    if saved.is_empty() {
        return card.image.is_some();
    }
    if saved == new
        || card
            .pending
            .as_ref()
            .is_some_and(|write| write.payload == new)
    {
        return true;
    }
    !card.speech() && card.image.is_none() && same(card, saved, new)
}

fn distance(from: usize, to: usize) -> isize {
    to as isize - from as isize
}

fn icon(text: &str) -> Option<&str> {
    text.split_whitespace().nth(1)
}

fn tool_row(text: &str) -> Option<String> {
    let row = text.lines().next()?.strip_prefix("-# ▸ ")?;
    let (row, _) = row.rsplit_once("  ")?;
    Some(
        row.split(' ')
            .filter(|word| {
                !word
                    .strip_prefix('×')
                    .is_some_and(|count| count.parse::<usize>().is_ok())
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn exact(saved: &str, new: &str) -> bool {
    match (tool_row(saved), tool_row(new)) {
        (Some(saved), Some(new)) => saved == new,
        _ => saved == new,
    }
}

fn same(card: &Card, saved: &str, new: &str) -> bool {
    if let (Some(saved), Some(new)) = (tool_row(saved), tool_row(new)) {
        let extends = |long: &str, short: &str| {
            long.strip_prefix(short)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        };
        return extends(&new, &saved) || extends(&saved, &new);
    }
    let alike = icon(saved) == icon(new);
    alike
        && (card.translated_payload.is_some() || new.starts_with(saved) || icon(new) == Some("할"))
}
