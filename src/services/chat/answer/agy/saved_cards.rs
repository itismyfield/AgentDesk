use crate::services::agy_acp::relay::output::{Activity, COMPLETION_ORDINAL, TurnOutput};
use crate::services::tui_o::store::agy_delivery::Card;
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
                shift.from = start;
                covered = start;
                shift.lines = 0;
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
            let text = card
                .pending
                .as_ref()
                .filter(|_| card.payload.is_empty())
                .map_or(card.payload.as_str(), |write| &write.payload);
            let shown = |ordinal| output.activity_text(ordinal, level);
            let held = (expected..=expected + span)
                .take_while(|at| *at < end)
                .any(|at| shown(at).is_some_and(|new| same(card, text, &new)));
            let found = if held {
                Some(expected)
            } else {
                (start..end)
                    .filter(|at| !continues_thought(output, *at))
                    .filter(|at| shown(*at).is_some_and(|new| exact(text, &new)))
                    .min_by_key(|at| at.abs_diff(expected))
            };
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
            moved |= shift.slot(at) != card.ordinal;
            shift.by = distance(at, card.ordinal);
            shift.from = at + span + 1;
            covered = (shift.from..end)
                .find(|next| !continues_thought(output, *next))
                .unwrap_or(end.max(shift.from));
            shift.lines = 0;
        }
        shift.from = covered;
        moved.then_some(shift)
    }
}

fn distance(from: usize, to: usize) -> isize {
    to as isize - from as isize
}

fn continues_thought(output: &TurnOutput, ordinal: usize) -> bool {
    let thought = |at: usize| matches!(output.activity[at].1, Activity::Thought(_));
    ordinal > 0
        && thought(ordinal)
        && thought(ordinal - 1)
        && output.activity[ordinal].0 == output.activity[ordinal - 1].0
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
