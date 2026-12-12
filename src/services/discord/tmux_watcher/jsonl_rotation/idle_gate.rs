//! Whether anybody currently holds a byte coordinate into the relay jsonl the
//! rotation is about to rewrite from its head (#5452 R2).
//!
//! `truncate_jsonl_head_safe` drops `D` bytes off the front, so every offset into
//! the file shifts by `D` and every offset already past the new EOF stops resolving.
//! That is only safe when no live reader is mid-file, and the reason it needs a gate
//! rather than a lock is that the readers are not all in this process and the writer
//! is in none of them: the wrapper appends from inside tmux, so nothing here can stop
//! it. What can be done is to rotate only at a moment when the coordinate holders are
//! provably at EOF, which is what this module decides.
//!
//! The decision is split in two on purpose. Everything that is a process-local fact
//! is judged here by [`rotation_idle_verdict`], a pure function over evidence
//! [`collect_rotation_idle_evidence`] gathered. Everything that needs the file's
//! length is NOT judged here: those coordinates leave as `eof_witnesses` and are
//! compared inside `truncate_jsonl_head_safe` against the length of the fd it already
//! holds open. A length read here would be a `metadata(path)` before that open, which
//! is the stat/open race #5452 PR-A exists to have closed.
//!
//! What the gate cannot see is a consumer whose operating condition is the absence of
//! an inflight row — `session_relay_sink::run_idle_jsonl_relay_loop` is one, since a
//! row-less channel is what puts it in charge. Term (e) admits exactly that state, so
//! no invariant here is enforced for that loop; the rotation-side mitigation for it is
//! the frontier realignment in the parent module, and it is best-effort.

use crate::services::discord::SharedData;
use crate::services::discord::inflight::{RelayOwnerKind, load_inflight_state};
use crate::services::provider::ProviderKind;
use serenity::model::id::ChannelId;
use std::path::Path;
use std::sync::Arc;

/// The inputs the async half of the rotation hands to the blocking half.
///
/// Everything here is already a local at the call site; the struct exists so the
/// `spawn_blocking` closure moves one value, and so the row and binding reads —
/// disk and a global lock respectively — happen on the blocking side.
pub(super) struct RotationIdleContext {
    pub(super) shared: Arc<SharedData>,
    pub(super) provider: ProviderKind,
    pub(super) channel_id: ChannelId,
    pub(super) current_offset: u64,
    pub(super) all_data_is_empty: bool,
}

/// The inflight row's contribution, folded to values so the verdict stays pure.
pub(super) struct RotationIdleRow {
    /// `effective_relay_owner_kind()`, never the raw field: a legacy row spelling
    /// watcher ownership as `watcher_owns_live_relay` carries `RelayOwnerKind::None`
    /// in the field itself and would pass an owner check that read it directly.
    pub(super) relay_owner_kind: RelayOwnerKind,
    /// `state.last_offset`, and `Some` only when the row's `output_path` is the file
    /// being rotated. A row pointed at some other file holds no coordinate into this
    /// one, so it contributes no witness.
    pub(super) last_offset_into_target: Option<u64>,
}

pub(super) struct RotationIdleEvidence {
    pub(super) current_offset: u64,
    pub(super) all_data_is_empty: bool,
    pub(super) committed_relay_offset: u64,
    pub(super) relay_emission_in_flight: bool,
    pub(super) row: Option<RotationIdleRow>,
    /// `binding.relay_last_offset()` for this tmux session, `Some` only when the
    /// binding's `relay_output_path()` is the file being rotated. The getter and not
    /// the raw `Option` field: it folds to `last_offset` when no relay override is
    /// set, which is the common shape, and reading the raw field would let every
    /// override-less binding through with no witness at all.
    pub(super) binding_relay_offset: Option<u64>,
}

/// Why a rotation was refused, as a value rather than a log string, so the backstop
/// ladder can carry which term is the sticky one instead of just saying "not
/// rotating".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RotationBusyTerm {
    /// Term (b): the watcher is holding read-but-undelivered bytes.
    PendingBuffer,
    /// Term (c): the frontier is already ahead of the reader, so realigning it
    /// comes before shortening the file underneath it.
    FrontierRegressed,
    /// Term (d): a relay POST for this channel is in flight.
    EmissionInFlight,
    /// Term (e): an inflight row names a live relay owner.
    RelayOwner(RelayOwnerKind),
    /// The gate said idle and `truncate_jsonl_head_safe` still declined: a witness
    /// disagreed with the fd's length, the length moved before the rename, or the
    /// entry was swapped. An under-cap file lands here too — the truncate answers the
    /// same "nothing was rewritten" for having no work as for a disagreement — so this
    /// term is counted on ordinary ticks and only the ladder's rungs, which need the
    /// file to be a multiple of the cap, are out of its reach.
    FdRefusal,
    /// Refused before the gate: this jsonl is not AgentDesk's to rewrite (PR-A).
    /// `provider_owned` is the classifier's `Foreign` verdict; `Unknown` (no proof
    /// of either owner) carries `false` and stays on the cap ladder.
    NotOwned { provider_owned: bool },
}

impl RotationBusyTerm {
    /// Stable label for the ladder's histogram key and log field.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::PendingBuffer => "pending_buffer",
            Self::FrontierRegressed => "frontier_regressed",
            Self::EmissionInFlight => "emission_in_flight",
            Self::RelayOwner(RelayOwnerKind::None) => "relay_owner:none",
            Self::RelayOwner(RelayOwnerKind::Watcher) => "relay_owner:watcher",
            Self::RelayOwner(RelayOwnerKind::StandbyRelay) => "relay_owner:standby_relay",
            Self::RelayOwner(RelayOwnerKind::SessionBoundRelay) => {
                "relay_owner:session_bound_relay"
            }
            Self::RelayOwner(RelayOwnerKind::Unknown) => "relay_owner:unknown",
            Self::FdRefusal => "fd_refusal",
            Self::NotOwned { .. } => "not_owned",
        }
    }
}

pub(super) enum RotationIdleVerdict {
    /// Clear on every process-local term. The coordinates that still need the file's
    /// length travel with the verdict and are settled against the fd.
    Idle {
        eof_witnesses: Vec<u64>,
    },
    Busy(RotationBusyTerm),
}

/// The process-local half of the gate: terms (b) through (e), decided on values.
///
/// Term (e) is an allow-list — a row is admitted only for `RelayOwnerKind::None`,
/// which is the bridge-owned/default shape — and that is the whole point of its
/// spelling. A deny-list of the live variants lets any variant added later pass
/// silently, and it has no arm at all for `None`, which is the `#[default]`.
///
/// A rebind-origin row gets no exemption. The `inflight::model` note that such a row
/// must be treated as absent answers "is there a live foreground turn"; the question
/// here is "does anyone hold a valid byte coordinate into this file", and for a
/// rebind-origin row the answer is yes — `manual_rebind` rebases `last_offset` and
/// plants it, and the recovery and idle-tmux readers then use that value to read this
/// file. Such a row is admitted by (e) and must still satisfy (f) below.
pub(super) fn rotation_idle_verdict(evidence: &RotationIdleEvidence) -> RotationIdleVerdict {
    if !evidence.all_data_is_empty {
        return RotationIdleVerdict::Busy(RotationBusyTerm::PendingBuffer);
    }
    if evidence.committed_relay_offset > evidence.current_offset {
        return RotationIdleVerdict::Busy(RotationBusyTerm::FrontierRegressed);
    }
    if evidence.relay_emission_in_flight {
        return RotationIdleVerdict::Busy(RotationBusyTerm::EmissionInFlight);
    }
    if let Some(row) = &evidence.row
        && row.relay_owner_kind != RelayOwnerKind::None
    {
        return RotationIdleVerdict::Busy(RotationBusyTerm::RelayOwner(row.relay_owner_kind));
    }

    // Term (a) is unconditional and is why the production slice is never empty; (f)
    // and (g) are vacuous when their holder does not exist or is pointed elsewhere.
    let mut eof_witnesses = vec![evidence.current_offset];
    eof_witnesses.extend(
        evidence
            .row
            .as_ref()
            .and_then(|row| row.last_offset_into_target),
    );
    eof_witnesses.extend(evidence.binding_relay_offset);
    RotationIdleVerdict::Idle { eof_witnesses }
}

/// The impure half: read the coordinator, the inflight row and the TUI runtime
/// binding once each, and fold them to values.
///
/// Cost lands only on the ~30s rotation cadence, and the row read is not a new kind
/// of cost — `refresh_watcher_turn_identity` already loads it every tick.
pub(super) fn collect_rotation_idle_evidence(
    context: &RotationIdleContext,
    tmux_session_name: &str,
    rotation_target: &Path,
) -> RotationIdleEvidence {
    let row = load_inflight_state(&context.provider, context.channel_id.get()).map(|state| {
        RotationIdleRow {
            relay_owner_kind: state.effective_relay_owner_kind(),
            last_offset_into_target: state
                .output_path
                .as_deref()
                .filter(|path| names_rotation_target(path, rotation_target))
                .map(|_| state.last_offset),
        }
    });
    let binding =
        crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(tmux_session_name)
            .filter(|binding| names_rotation_target(binding.relay_output_path(), rotation_target))
            .map(|binding| binding.relay_last_offset());
    RotationIdleEvidence {
        current_offset: context.current_offset,
        all_data_is_empty: context.all_data_is_empty,
        committed_relay_offset: context.shared.committed_relay_offset(context.channel_id),
        relay_emission_in_flight: context.shared.relay_emission_in_flight(context.channel_id),
        row,
        binding_relay_offset: binding,
    }
}

/// Whether `candidate` names the file being rotated. `rotation_target` arrives
/// already resolved — it is the path the ownership verdict was reached on — so the
/// comparison is canonical against canonical.
///
/// A candidate that will not resolve counts as a different file, which admits the
/// rotation rather than blocking it. That direction is sound by elimination, not by
/// optimism: the rotation target at this moment is a path that has resolved and been
/// opened, so a path that does not resolve is not it. What is left is the narrow case
/// of a candidate relinked between resolving here and the fd downstream, which is the
/// same microsecond-scale TOCTOU the append detector's own limit is stated at.
fn names_rotation_target(candidate: &str, rotation_target: &Path) -> bool {
    std::fs::canonicalize(candidate).is_ok_and(|resolved| resolved == rotation_target)
}

#[cfg(test)]
mod rotation_idle_gate_tests {
    use super::*;
    use crate::services::discord::inflight::InflightTurnState;

    const READER_AT_EOF: u64 = 4_096;

    fn row_for_test(output_path: &str, last_offset: u64) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Claude,
            777,
            None,
            5,
            1001,
            1002,
            "prompt".to_string(),
            None,
            Some("AgentDesk-claude-rot-5452-collect".to_string()),
            Some(output_path.to_string()),
            None,
            last_offset,
        )
    }

    /// Term (f)'s path check, driven through the collector: the row's coordinate
    /// counts only when the row is pointed at the file being rotated.
    #[test]
    fn the_inflight_rows_offset_contributes_a_witness_only_for_this_file() {
        let _host = crate::config::pin_runtime_host_for_test();

        let session = "AgentDesk-claude-rot-5452-row";
        let relay = crate::services::session_host::session_temp_path(session, "jsonl");
        std::fs::create_dir_all(Path::new(&relay).parent().expect("parent")).expect("create dir");
        std::fs::write(&relay, b"{\"type\":\"assistant\"}\n").expect("write fixture");
        let target = std::fs::canonicalize(&relay).expect("relay resolves");
        let elsewhere = Path::new(&relay).with_extension("other.jsonl");
        std::fs::write(&elsewhere, b"{\"type\":\"assistant\"}\n").expect("write sibling");

        let channel_id = ChannelId::new(1_479_662_682_909_966_492);
        let context = RotationIdleContext {
            shared: crate::services::discord::make_shared_data_for_tests(),
            provider: ProviderKind::Claude,
            channel_id,
            current_offset: READER_AT_EOF,
            all_data_is_empty: true,
        };
        let collect = || collect_rotation_idle_evidence(&context, session, &target);

        assert!(
            collect().row.is_none(),
            "no row, nothing to hold a coordinate"
        );

        let mut state = row_for_test(&relay, READER_AT_EOF - 4);
        state.channel_id = channel_id.get();
        crate::services::discord::inflight::save_inflight_state(&state).expect("save row");
        let row = collect().row.expect("the row is there");
        assert_eq!(row.relay_owner_kind, RelayOwnerKind::None);
        assert_eq!(
            row.last_offset_into_target,
            Some(READER_AT_EOF - 4),
            "a row pointed at this file carries its coordinate to the fd check"
        );

        let mut state = row_for_test(&elsewhere.display().to_string(), READER_AT_EOF - 4);
        state.channel_id = channel_id.get();
        crate::services::discord::inflight::save_inflight_state(&state).expect("save row");
        let row = collect().row.expect("the row is there");
        assert_eq!(
            row.last_offset_into_target, None,
            "a row pointed at another file holds nothing into this one"
        );
    }
}
