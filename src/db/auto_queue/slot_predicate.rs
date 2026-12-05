//! Single source of truth for the "an active dispatch already occupies this
//! slot" SQL predicate (#3040).
//!
//! This predicate previously lived, character-for-character, in at least five
//! places (`claim.rs` NOT EXISTS / EXISTS builders, `slots.rs` inline COUNT,
//! and a hand-ported Rust loop in `services/auto_queue/runtime.rs`). Each copy
//! had to be edited in lockstep — a slot double-allocation / permanent-occupancy
//! footgun. Everything now routes through [`active_dispatch_on_slot_predicate`]
//! so the semantics can only diverge here.
//!
//! Semantics: a `task_dispatches` row "actively occupies" `slot_expr` for
//! `agent_expr` when ALL of the following hold:
//! - `status IN ('pending', 'dispatched')`
//! - its `context.slot_index` (see [`dispatch_slot_index_expr`]) equals `slot_expr`
//! - `context.sidecar_dispatch` is not `true`
//! - `context.phase_gate` is absent
//! - it is NOT a quiescent review-class dispatch: i.e. either it is not a
//!   review / review-decision / create-pr dispatch, OR it is still `pending`,
//!   OR a live (non-terminal) session is still attached to it.

/// EXISTS vs NOT EXISTS wrapping for the slot-occupancy predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchSlotPolarity {
    /// `EXISTS (...)` — true when an active dispatch occupies the slot.
    Exists,
    /// `NOT EXISTS (...)` — true when the slot is free of active dispatches.
    NotExists,
}

impl DispatchSlotPolarity {
    fn keyword(self) -> &'static str {
        match self {
            DispatchSlotPolarity::Exists => "EXISTS",
            DispatchSlotPolarity::NotExists => "NOT EXISTS",
        }
    }
}

/// SQL expression that extracts a dispatch row's `context.slot_index` as a
/// `BIGINT`, defaulting to `-1` when the context is empty / null / missing the
/// key. `column` is the (optionally qualified) `context` column reference,
/// e.g. `"d.context"` for an aliased table or `"context"` when unqualified.
pub(crate) fn dispatch_slot_index_expr(column: &'static str) -> String {
    format!(
        "COALESCE(NULLIF((COALESCE(NULLIF({column}, ''), '{{}}')::jsonb)->>'slot_index', '')::BIGINT, -1)"
    )
}

/// SQL boolean expression that extracts `context.<key>` as a BOOLEAN, defaulting
/// to `FALSE`.
fn dispatch_bool_flag_expr(column: &'static str, key: &'static str) -> String {
    format!("COALESCE(((COALESCE(NULLIF({column}, ''), '{{}}')::jsonb)->>'{key}')::BOOLEAN, FALSE)")
}

/// SQL expression accessing `context.<key>` as raw JSONB (for `IS NULL` tests).
fn dispatch_json_member_expr(column: &'static str, key: &'static str) -> String {
    format!("(COALESCE(NULLIF({column}, ''), '{{}}')::jsonb)->'{key}'")
}

/// Builds the `EXISTS (...)` / `NOT EXISTS (...)` predicate that tests whether
/// an active dispatch occupies `slot_expr` for `agent_expr`.
///
/// `agent_expr` and `slot_expr` are inlined SQL expressions (column references
/// such as `"s.agent_id"` / `"s.slot_index"`, or bind placeholders such as
/// `"$1"` / `"$2"`). `extra_clause`, when `Some`, is appended verbatim as an
/// additional `AND (...)` filter inside the subquery (used to exclude a
/// specific dispatch id, e.g. `"d.id != $3"`).
pub fn active_dispatch_on_slot_predicate(
    agent_expr: &'static str,
    slot_expr: &'static str,
    polarity: DispatchSlotPolarity,
    extra_clause: Option<&'static str>,
) -> String {
    let slot_index = dispatch_slot_index_expr("d.context");
    let sidecar = dispatch_bool_flag_expr("d.context", "sidecar_dispatch");
    let phase_gate = dispatch_json_member_expr("d.context", "phase_gate");
    let extra = match extra_clause {
        Some(clause) => format!("\n               AND ({clause})"),
        None => String::new(),
    };
    format!(
        "{keyword} (
             SELECT 1
             FROM task_dispatches d
             WHERE d.to_agent_id = {agent_expr}
               AND d.status IN ('pending', 'dispatched')
               AND {slot_index} = {slot_expr}
               AND {sidecar} = FALSE
               AND {phase_gate} IS NULL{extra}
               AND (
                   COALESCE(d.dispatch_type, 'implementation') NOT IN ('review', 'review-decision', 'create-pr')
                   OR d.status = 'pending'
                   OR EXISTS (
                       SELECT 1
                       FROM sessions s
                       WHERE s.active_dispatch_id = d.id
                         AND COALESCE(s.status, '') NOT IN ('disconnected', 'completed', 'failed', 'cancelled')
                   )
               )
         )",
        keyword = polarity.keyword(),
    )
}
