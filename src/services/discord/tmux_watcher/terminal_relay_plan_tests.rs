//! #5175 soft-terminal delivery-authority tests for the terminal relay plan.
//!
//! Split out of `terminal_relay_plan.rs` to keep that module inside the
//! `src/services/discord/tmux_watcher/**` namespace size cap.

use super::orphan_terminal_frame::{
    OrphanTerminalFrameFacts, TERMINAL_FRAME_OWNER_OR_RECORD_INVARIANT,
    observe_orphan_terminal_frame,
};
use super::rowless_delivery_authority::{lease_has_live_holder, ledger_owes_output};
use super::*;
use crate::services::discord::inflight::RelayOwnerKind;
use crate::services::discord::{DeliveryLeaseKey, LeaseHolder, LeaseOutcome, LeaseSnapshot};

const SESSION: &str = "AgentDesk-claude-adk-cc";
pub(super) const FRAME_START: u64 = 1_534_426;
const TURN_START: u64 = 1_534_500;
pub(super) const FRAME_END: u64 = 1_650_085;
/// A partial JSONL line read past the frame, so `current_offset` sits beyond the consumed end.
pub(super) const UNPROCESSED_TAIL: &str = "{\"type\":\"user\",\"message\":";
const WATCHER_NONCE: &str = "nonce-bound-while-consuming-this-turn";

fn row(turn_nonce: Option<&str>, owner: RelayOwnerKind) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        42,
        Some("adk-cc".to_string()),
        7,
        0,
        0,
        "prompt".to_string(),
        None,
        Some(SESSION.to_string()),
        Some("/tmp/out.jsonl".to_string()),
        Some("/tmp/in.fifo".to_string()),
        TURN_START,
    );
    state.turn_start_offset = Some(TURN_START);
    state.turn_nonce = turn_nonce.map(str::to_owned);
    state.set_relay_owner_kind(owner);
    state
}

/// The binding a TUI-direct turn produces: the pre-turn startup snapshot is
/// absent, so the pre-#5175 verdict is false.
fn tui_direct_binding() -> WatcherSoftTerminalAuthority {
    watcher_soft_terminal_has_turn_authority(None, SESSION, FRAME_START, Some(WATCHER_NONCE))
}

#[test]
fn forged_soft_terminal_is_denied_even_when_the_startup_snapshot_authorized_5175() {
    // The snapshot verdict is TRUE here (exact resume-floor match on the
    // pre-turn snapshot). If the decision still consulted it, a forged
    // ownerless row at turn end would be waved through.
    let mut snapshot = row(Some(WATCHER_NONCE), RelayOwnerKind::Watcher);
    snapshot.turn_start_offset = Some(FRAME_START);
    snapshot.last_offset = FRAME_START;
    let binding = watcher_soft_terminal_has_turn_authority(
        Some(&snapshot),
        SESSION,
        FRAME_START,
        Some(WATCHER_NONCE),
    );
    assert!(binding.startup_snapshot_authorized());

    let (authorized, denial) = watcher_soft_terminal_direct_send_authority(
        &binding,
        Some(&row(Some(WATCHER_NONCE), RelayOwnerKind::None)),
        FRAME_END,
        Some(WatcherTerminalKind::SoftStopHookSummary),
        RowlessDeliveryAuthority::default(),
    );

    assert!(!authorized);
    assert_eq!(denial, Some(SoftTerminalAuthorityDenial::RelayOwnerNone));
}

// ---------------------------------------------------------------------------
// #5464 T5 C1 — `no_inflight_row` is a STRUCTURAL signal, not a delivery verdict.
//
// T5 AC1: the absence of a durable inflight row does not end Discord delivery
// authority; authority is derived from the DeliveryJournal's OutputObligation
// and the delivery lease. The 27-hour live sample that opened C1 counted 150
// `soft_terminal_denial="no_inflight_row"` frames (of 753 `NO delivery owner`)
// with `inflight_present=false` — terminal bodies that reached no channel.
// ---------------------------------------------------------------------------

#[test]
fn rowless_soft_terminal_stays_a_delivery_candidate_on_a_ledger_obligation_5464_c1() {
    // The audit's closing scenario: row absent, but the ledger still owes output
    // for this frame. The structural signal must not end delivery on its own.
    let (authorized, denial) = watcher_soft_terminal_direct_send_authority(
        &tui_direct_binding(),
        None,
        FRAME_END,
        Some(WatcherTerminalKind::SoftStopHookSummary),
        RowlessDeliveryAuthority {
            ledger_obligation_open: true,
            delivery_lease_present: false,
        },
    );

    assert!(
        authorized,
        "an unsettled ledger obligation must keep a rowless soft terminal a delivery candidate (T5 AC1)"
    );
    assert_eq!(
        denial, None,
        "a frame that is no longer refused must not be blamed for a denial"
    );
}

#[test]
fn rowless_soft_terminal_is_still_denied_without_ledger_or_lease_5464_c1() {
    // The other side of the contract, asserted because AC1 removes the row's
    // veto without handing delivery to a frame nobody owes. Ledger settled, no
    // lease → the historical refusal stands unchanged.
    let (authorized, denial) = watcher_soft_terminal_direct_send_authority(
        &tui_direct_binding(),
        None,
        FRAME_END,
        Some(WatcherTerminalKind::SoftStopHookSummary),
        RowlessDeliveryAuthority {
            ledger_obligation_open: false,
            delivery_lease_present: false,
        },
    );

    assert!(!authorized);
    assert_eq!(
        denial,
        Some(SoftTerminalAuthorityDenial::NoInflightRow),
        "with neither AC1 operand the structural refusal must survive"
    );
}

// #5941: the durable record at the #5175 loss seam, and the observability that
// stops "there is no record" from reading as "there is no problem".

pub(super) const LOST_BODY: &str =
    "the assistant answer the sink declined and the watcher could not send";
const LOST_CHANNEL: u64 = 1_479_671_298_497_183_835;
pub(super) const SENT_PREFIX: usize = 4_096;
/// The incident shape: a soft terminal, `TurnStartOutsideFrame` (the denial the
/// stale 1h45m-old inflight row produced 33 times), and an unsent tail nobody
/// delivered.
fn orphan_facts() -> OrphanTerminalFrameFacts<'static> {
    OrphanTerminalFrameFacts {
        o_tail_covered: None,
        denial: Some(SoftTerminalAuthorityDenial::TurnStartOutsideFrame),
        watcher_direct_fallback_requested: true,
        watcher_direct_fallback_authorized: false,
        session_bound_relay_owns_terminal_delivery: false,
        duplicate_guard_refused_body: false,
        current_response: LOST_BODY,
        response_sent_offset: SENT_PREFIX,
        full_response_len: SENT_PREFIX + LOST_BODY.len(),
        data_start_offset: FRAME_START,
        current_offset: FRAME_END,
        terminal_event_consumed_offset: FRAME_END,
        watcher_resend_committed: FRAME_START,
        terminal_kind: Some(WatcherTerminalKind::SoftStopHookSummary),
        session_bound_ack_outcome: SessionBoundRelayAckOutcome::NotDelivered,
        inflight_present: true,
        inflight_relay_owner: "none",
        startup_snapshot_authority: false,
        tmux_session_name: SESSION,
        placeholder_msg_id: Some(serenity::MessageId::new(5_941_000)),
        request_owner_user_id: Some(343_742_347_365_974_026),
    }
}

#[test]
fn a_body_the_sink_already_put_on_screen_requires_no_record_5941() {
    // The #5941 r1 P1-1 interleaving: the sink's POST landed but its commit
    // proof did not (`SentButUncommitted` -> `TerminalUnknown` -> `RingUnknown`),
    // so `session_bound_ack_confirms_transport` is false and the watcher denies
    // itself in the SAME pass — every watcher-side conjunct then reads "nobody
    // delivered this" about a body the user is already reading. `TimedOut` is NOT
    // the same shape and stays recordable: it is the deadline fall-through in
    // `wait_for_session_bound_relay_delivery_ack`, returned after the ack ring
    // stayed SILENT and never settled afterwards — an absence of evidence, which
    // is the case the record exists for. The table is every non-transport-
    // confirming arm, i.e. all seven that reach this seam.
    for (ack, want) in [
        (SessionBoundRelayAckOutcome::RingUnknown, false),
        (SessionBoundRelayAckOutcome::TimedOut, true),
        (SessionBoundRelayAckOutcome::NotDelivered, true),
        (SessionBoundRelayAckOutcome::Dropped, true),
        (SessionBoundRelayAckOutcome::SinkError, true),
        (SessionBoundRelayAckOutcome::MissingTarget, true),
        (SessionBoundRelayAckOutcome::NotAttempted, true),
    ] {
        let facts = OrphanTerminalFrameFacts {
            session_bound_ack_outcome: ack,
            ..orphan_facts()
        };
        assert_eq!(facts.record_required(), want, "{ack:?} decides wrong");
    }

    // The same question asked of the offset authority: a range at or below the
    // committed floor was delivered, which is why the sibling
    // `SkipAlreadyCommitted` arm suppresses a re-send over it.
    for committed in [FRAME_END, FRAME_END + 1] {
        let delivered = OrphanTerminalFrameFacts {
            watcher_resend_committed: committed,
            ..orphan_facts()
        };
        assert!(!delivered.record_required(), "floor {committed} covers");
    }
    // One byte short of the range end is NOT a delivery: the tail is still lost.
    let partial = OrphanTerminalFrameFacts {
        watcher_resend_committed: FRAME_END - 1,
        ..orphan_facts()
    };
    assert!(partial.record_required());
}

#[test]
fn a_frame_someone_else_delivered_requires_no_record_5941() {
    // Each of these means the body was NOT lost: the sink committed it, the
    // duplicate guard saw it in the channel, or the watcher was authorized.
    //
    // #5978 P1-1: the duplicate case pairs with `watcher_direct_fallback_authorized:
    // false`, reachable only since the seam reads the RAW #4081/#4714 verdict — the
    // routed flag ANDs in that same authorization, so this case used to assert over a
    // state the wiring could not build. `..._is_not_admitted_to_the_record_5941` drives
    // the pairing through production; this one pins the predicate.
    for facts in [
        OrphanTerminalFrameFacts {
            session_bound_relay_owns_terminal_delivery: true,
            ..orphan_facts()
        },
        OrphanTerminalFrameFacts {
            duplicate_guard_refused_body: true,
            ..orphan_facts()
        },
        OrphanTerminalFrameFacts {
            watcher_direct_fallback_authorized: true,
            ..orphan_facts()
        },
        OrphanTerminalFrameFacts {
            watcher_direct_fallback_requested: false,
            ..orphan_facts()
        },
    ] {
        assert!(
            !facts.record_required(),
            "a frame with a delivery owner must not be dead-lettered"
        );
    }
}

#[test]
fn frames_outside_the_i17_denial_scope_do_not_increment_the_cause_counter_5988() {
    let root = tempfile::tempdir().expect("isolated runtime root");
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = serenity::ChannelId::new(1_479_671_298_497_183_838);
    for (boundary, facts) in [
        (
            "authorized",
            OrphanTerminalFrameFacts {
                watcher_direct_fallback_authorized: true,
                ..orphan_facts()
            },
        ),
        (
            "not requested",
            OrphanTerminalFrameFacts {
                watcher_direct_fallback_requested: false,
                ..orphan_facts()
            },
        ),
    ] {
        let (healthy, events) =
            crate::services::observability::events::test_capture::capture_sync(|| {
                observe_orphan_terminal_frame(&shared, channel, &ProviderKind::Claude, &facts)
            });
        assert!(healthy, "{boundary} is outside the I17 denial scope");
        let denial_counter_delta: u64 = events
            .iter()
            .filter(|event| {
                event.event_type == "relay_root_cause_counter"
                    && event.channel_id == Some(channel.get())
                    && event.payload["counter"]
                        == SoftTerminalAuthorityDenial::TurnStartOutsideFrame.metric_name()
            })
            .filter_map(|event| event.payload["delta"].as_u64())
            .sum();
        assert_eq!(
            denial_counter_delta, 0,
            "{boundary} must not count as denial"
        );
    }
}

#[test]
fn a_dropped_body_with_no_durable_record_violates_i17_5941() {
    // I17 (`docs/relay-state-contract.md`): a terminal frame carrying a body
    // ends with a delivery owner or a record. Force the violating state — a
    // record-required frame with NO pool to record into — and prove the check
    // FIRES. The pre-fix code read the absence of a record as the absence of a
    // problem and reported `healthy` while three answers were gone.
    let root = tempfile::tempdir().expect("isolated runtime root");
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    assert!(
        shared.pg_pool.is_none(),
        "the violating state requires an unconfigured dead-letter sink"
    );
    let channel = serenity::ChannelId::new(LOST_CHANNEL);
    let observe = |facts: &OrphanTerminalFrameFacts<'_>| {
        observe_orphan_terminal_frame(&shared, channel, &ProviderKind::Claude, facts)
    };

    assert!(
        !observe(&orphan_facts()),
        "a body dropped with no delivery owner AND no durable record must violate I17"
    );

    // Same seam, but the body is not lost: no record is owed, so nothing pages.
    for benign in [
        OrphanTerminalFrameFacts {
            session_bound_relay_owns_terminal_delivery: true,
            ..orphan_facts()
        },
        OrphanTerminalFrameFacts {
            current_response: "",
            ..orphan_facts()
        },
        OrphanTerminalFrameFacts {
            denial: None,
            ..orphan_facts()
        },
    ] {
        assert!(
            observe(&benign),
            "a frame with an owner, no body, or no denial must not page as an unrecorded loss"
        );
    }

    // #5941 r1: pin the guarantee at the level the code provides. A restart
    // re-observing the same frame observes it AGAIN — no dedup key — so `D` may
    // carry duplicates, exactly as the contract doc says.
    assert!(!observe(&orphan_facts()) && !observe(&orphan_facts()));

    assert_eq!(
        TERMINAL_FRAME_OWNER_OR_RECORD_INVARIANT, "terminal_frame_has_a_delivery_owner_or_a_record",
        "the invariant key is the alert table's status filter and the contract doc's key"
    );
}

/// Losses ADMITTED for `channel` — the aggregate counter the seam raises only
/// after `record_required` passes, i.e. exactly when a DLQ row is owed.
fn admitted_losses(channel: u64) -> u64 {
    crate::services::observability::metrics::snapshot()
        .into_iter()
        .filter(|row| row.channel_id == channel)
        .map(|row| row.relay_terminal_authority_denied)
        .sum()
}

/// The same pass under a root the caller pinned before creating a PostgreSQL database.
pub(super) async fn admitted_losses_under_root(
    root: &std::path::Path,
    channel_id: u64,
    already_on_channel: bool,
    pg_pool: Option<sqlx::PgPool>,
) -> u64 {
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(pg_pool);
    let channel = serenity::ChannelId::new(channel_id);
    let http = std::sync::Arc::new(serenity::Http::new("fixture-no-network"));
    let provider = ProviderKind::Claude;
    let session = SESSION.to_string();
    if already_on_channel {
        crate::services::discord::outbound::delivery_record::record_delivered_content_fingerprint(
            &provider, channel, &session, LOST_BODY,
        );
    }
    let before = admitted_losses(channel_id);
    let output_path = root.join("out.jsonl").display().to_string();
    let all_data = UNPROCESSED_TAIL.to_string();
    let full_response = format!("{}{LOST_BODY}", "x".repeat(SENT_PREFIX));
    let tool_state = WatcherToolState::new();
    let context = TerminalRelayPlanContext {
        evidence_source: None,
        http: &http,
        shared: &shared,
        channel_id: channel,
        watcher_provider: &provider,
        tmux_session_name: &session,
        output_path: &output_path,
        inflight_before_relay: &None,
        cached_relay_producer: &None,
        prompt_anchor_present_before_relay: false,
        external_input_lease_before_relay: false,
        session_bound_relay_turn_fully_mirrored: false,
        session_bound_relay_turn_first_forwarded_sequence: None,
        split_trailing_turn_follows: false,
        startup_soft_terminal_authority: tui_direct_binding(),
    };
    let locals = TerminalRelayPlanLocals {
        current_offset: FRAME_END + UNPROCESSED_TAIL.len() as u64,
        data_start_offset: FRAME_START,
        turn_data_start_offset: FRAME_START,
        all_data: &all_data,
        full_response: &full_response,
        restored_response_seed: &Default::default(),
        response_sent_offset: SENT_PREFIX,
        has_assistant_response: true,
        terminal_kind: Some(WatcherTerminalKind::SoftStopHookSummary),
        task_notification_kind: None,
        assistant_text_seen: true,
        // `should_direct_send` never asks for FRESHNESS, so a leftover buffer is
        // still relayed — that is how the duplicate guard comes to matter here.
        fresh_assistant_text_seen: false,
        tool_state: &tool_state,
        placeholder_msg_id: None,
        status_panel_msg_id: None,
    };
    let mut session_bound_relay_ack = None;
    let mut monitor_auto_turn_claimed = false;
    let mut monitor_auto_turn_finished = false;
    let mut monitor_auto_turn_synthetic_msg_id = None;
    let mut monitor_auto_turn_ledger_generation = None;
    let mut state = TerminalRelayPlanState {
        all_data_session_bound_relay_ack: &mut session_bound_relay_ack,
        monitor_auto_turn_claimed: &mut monitor_auto_turn_claimed,
        monitor_auto_turn_finished: &mut monitor_auto_turn_finished,
        monitor_auto_turn_synthetic_msg_id: &mut monitor_auto_turn_synthetic_msg_id,
        monitor_auto_turn_ledger_generation: &mut monitor_auto_turn_ledger_generation,
    };

    let outcome = run_terminal_relay_plan(&context, locals, &mut state).await;
    assert!(
        matches!(outcome, TerminalRelayPlanOutcome::Proceed(_)),
        "the plan must reach its terminal decision rather than bailing before the seam"
    );
    admitted_losses(channel_id) - before
}

