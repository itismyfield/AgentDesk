use super::*;
use crate::services::discord::inflight::InflightTurnState;

fn state_for_turn(user_msg_id: u64, tmux_session_name: &str) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Codex,
        42,
        Some("adk-cdx".to_string()),
        7,
        user_msg_id,
        user_msg_id + 1,
        "prompt".to_string(),
        None,
        Some(tmux_session_name.to_string()),
        Some("/tmp/out.jsonl".to_string()),
        Some("/tmp/in.fifo".to_string()),
        0,
    );
    state.turn_nonce = Some(format!("turn-nonce-{user_msg_id}"));
    state
}

// #3016 codex R2 (offset-aliasing id-selection). Exercises the SELECTION
// path the call site uses (`pinned_finalize_user_msg_id`) — which the
// direct-helper `stale_normal_completion_does_not_release_newer_active_turn`
// test does NOT cover. The hazard: a follow-up turn on the SAME session whose
// `turn_start_offset >= current_offset` (it begins AFTER the range this
// completion covers) sits in `inflight_before_relay`; passing its id to the
// finalizer would release the WRONG (newer, still-running) turn. The
// selection must return 0 in that case, mirroring the watcher-yield guard at
// tmux.rs:2110-2111.
fn state_with_offsets(
    user_msg_id: u64,
    tmux_session_name: &str,
    turn_start_offset: Option<u64>,
    last_offset: u64,
) -> InflightTurnState {
    let mut state = state_for_turn(user_msg_id, tmux_session_name);
    state.last_offset = last_offset;
    state.turn_start_offset = turn_start_offset;
    state
}

#[test]
fn no_inflight_offset_key_still_refuses_append_edit_tail_duplicate_4277() {
    let temp = tempfile::TempDir::new().expect("temp runtime root");
    let _root_guard = crate::config::set_agentdesk_root_for_test(temp.path());

    let provider = ProviderKind::Claude;
    let session = "AgentDesk-claude-adk-cc-4277";
    let channel_id = poise::serenity_prelude::ChannelId::new(7_4277);
    let body = "already edited prose tail";
    let gen_path = crate::services::tmux_common::session_temp_path(session, "generation");
    std::fs::create_dir_all(std::path::Path::new(&gen_path).parent().unwrap()).unwrap();
    std::fs::write(&gen_path, b"1").unwrap();
    crate::services::discord::outbound::delivery_record::record_delivered_content_fingerprint(
        &provider, channel_id, session, body,
    );

    let key = pinned_delivery_lease_key(channel_id, 33, None, session, 2_484_989, 2_484_000);
    assert!(
        !key.is_degenerate_legacy(),
        "the observed range must promote the lease out of the channel-only legacy class"
    );
    assert_eq!(
        watcher_direct_terminal_response_decision(
            &provider, channel_id, 33, session, None, 2_484_989, false, body,
        ),
        WatcherDirectTerminalResponseDecision::RefusedDegenerateDuplicate,
        "promoting the lease identity must not disable the content guard that blocks an append-edit tail reattachment"
    );
}

// #5175 shared fixture. `SESSION_5175` is the wedged channel's tmux session;
// the frame under relay covers transcript bytes [FRAME_START, FRAME_END) and
// the turn that produced it started inside that range.
const SESSION_5175: &str = "AgentDesk-claude-adk-cc";
const FRAME_START_5175: u64 = 1_534_426;
const TURN_START_5175: u64 = 1_534_500;
const FRAME_END_5175: u64 = 1_650_085;

/// A watcher-owned inflight row for a turn that started inside the relayed
/// frame — i.e. exactly what a TUI-direct turn leaves behind at turn END, and
/// exactly what the `startup_inflight_snapshot` could never contain.
fn pre_relay_row_5175() -> InflightTurnState {
    let mut state = state_with_offsets(0, SESSION_5175, Some(TURN_START_5175), TURN_START_5175);
    state.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
    state
}

/// The watcher binding as captured at turn-stream exit, carrying the nonce the
/// watcher bound while consuming the turn. The startup snapshot is `None` for a
/// TUI-direct turn: the watcher re-entered the collector before the user typed.
fn binding_5175(watcher_turn_nonce: Option<&str>) -> WatcherSoftTerminalAuthority {
    watcher_soft_terminal_has_turn_authority(
        None,
        SESSION_5175,
        FRAME_START_5175,
        watcher_turn_nonce,
    )
}

#[test]
fn tui_direct_soft_terminal_gains_authority_from_pre_relay_inflight_5175() {
    let row = pre_relay_row_5175();
    let nonce = row.turn_nonce.clone().unwrap();
    let binding = binding_5175(Some(&nonce));

    // Direction ①: the pre-turn snapshot verdict was and stays false — the row
    // did not exist yet — but the row that exists at turn END authorizes.
    assert!(
        !binding.startup_snapshot_authorized(),
        "the pre-#5175 snapshot rule must still refuse; the fix must not come from the snapshot"
    );
    assert_eq!(
        binding.authorize_pre_relay_inflight(Some(&row), FRAME_END_5175),
        Ok(()),
        "a TUI-direct soft terminal whose own inflight row started inside the relayed frame must hold delivery authority"
    );
}

// ---------------------------------------------------------------------------
// #5175 direction ②: the four surviving conjuncts must each independently
// refuse a forged soft terminal. Over-permissiveness is the real risk of moving
// the authority read to the pre-relay row, so every conjunct is pinned on its
// own, with all the others satisfied.
// ---------------------------------------------------------------------------

#[test]
fn forged_soft_terminal_from_another_tmux_session_is_refused_5175() {
    let mut row = pre_relay_row_5175();
    row.tmux_session_name = Some("AgentDesk-claude-other".to_string());
    let nonce = row.turn_nonce.clone().unwrap();

    assert_eq!(
        binding_5175(Some(&nonce)).authorize_pre_relay_inflight(Some(&row), FRAME_END_5175),
        Err(SoftTerminalAuthorityDenial::SessionMismatch)
    );
}

#[test]
fn degenerate_duplicate_refusal_core_gates_on_pending_boundary_4714() {
    // Pure decision core (#4081/#4714). A byte-identical re-post with no fresh
    // in-range text and NO pending user boundary is the only refusal case.
    assert!(
        degenerate_duplicate_refuses_delivery(true, false, false),
        "#4081: a true re-post (no fresh text, no pending boundary) must be refused"
    );
    // #4714: a pending user boundary marks a live follow-up turn — never suppress.
    assert!(
        !degenerate_duplicate_refuses_delivery(true, false, true),
        "#4714: a pending user boundary must relay even on a fingerprint collision"
    );
    // Fresh in-range assistant text is a real new answer regardless of boundary.
    assert!(!degenerate_duplicate_refuses_delivery(true, true, false));
    // A non-duplicate body always relays.
    assert!(!degenerate_duplicate_refuses_delivery(false, false, false));
}

#[test]
fn pending_user_boundary_relays_fingerprint_collision_followup_4714() {
    // #4714 regression (end-to-end through the real prompt-anchor gate): a
    // no-inflight follow-up turn whose body byte-collides with a prior delivered
    // fingerprint MUST still be relayed while a user boundary is pending (prompt
    // anchor present), while a genuine re-post of the same delivered turn (anchor
    // cleared, no boundary) MUST still be refused (#4081).
    let temp = tempfile::TempDir::new().expect("temp runtime root");
    let _root_guard = crate::config::set_agentdesk_root_for_test(temp.path());

    let provider = ProviderKind::Codex;
    let session = "AgentDesk-codex-adk-cdx-4714";
    let channel_id = poise::serenity_prelude::ChannelId::new(7_4714);
    let body = "identical answer body";
    let gen_path = crate::services::tmux_common::session_temp_path(session, "generation");
    std::fs::create_dir_all(std::path::Path::new(&gen_path).parent().unwrap()).unwrap();
    std::fs::write(&gen_path, b"1").unwrap();
    // The prior turn was already delivered — its content fingerprint is on record.
    crate::services::discord::outbound::delivery_record::record_delivered_content_fingerprint(
        &provider, channel_id, session, body,
    );

    // A new follow-up user turn arrives -> a prompt anchor is recorded and is still
    // pending (no response delivered for it yet).
    crate::services::tui_prompt_dedupe::record_prompt_anchor(
        provider.as_str(),
        session,
        channel_id.get(),
        1_528_976_408_649_531_434,
    );

    // #4714 core: identical fingerprint + no fresh in-range text + degenerate id-0
    // key, BUT a user boundary is pending -> a genuinely new follow-up turn whose
    // identity was lost. It must NOT be suppressed.
    let followup_decision = watcher_direct_terminal_response_decision(
        &provider, channel_id, 33, session, None, 50, false, body,
    );
    assert_eq!(
        followup_decision,
        WatcherDirectTerminalResponseDecision::Send,
        "a no-inflight follow-up turn with a pending prompt anchor must relay even when its \
         body collides with a prior delivered fingerprint (#4714)"
    );
    assert!(followup_decision.has_sendable_body());
    assert!(!followup_decision.refused_duplicate());

    // The follow-up's response is delivered -> its prompt anchor clears. The exact
    // same collision with NO pending boundary is now a genuine re-post and must
    // still be refused, preserving #4081.
    let cleared = crate::services::tui_prompt_dedupe::take_prompt_anchor_for_response(
        provider.as_str(),
        session,
        channel_id.get(),
    );
    assert!(
        cleared.is_some(),
        "the pending prompt anchor must clear on delivery"
    );
    let repost_decision = watcher_direct_terminal_response_decision(
        &provider, channel_id, 33, session, None, 50, false, body,
    );
    assert_eq!(
        repost_decision,
        WatcherDirectTerminalResponseDecision::RefusedDegenerateDuplicate,
        "a genuine re-post of an already-delivered turn (no pending boundary) must still be \
         deduped so #4081 does not regress"
    );
    assert!(repost_decision.refused_duplicate());
}

#[test]
fn long_chunk_delivery_fingerprint_refuses_phantom_rerelay_4081() {
    let temp = tempfile::TempDir::new().expect("temp runtime root");
    let _root_guard = crate::config::set_agentdesk_root_for_test(temp.path());

    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let session = "AgentDesk-codex-adk-cdx-long-4081";
    let channel_id = poise::serenity_prelude::ChannelId::new(7_4082);
    let body = "long terminal body\n".repeat(180);
    let gen_path = crate::services::tmux_common::session_temp_path(session, "generation");
    std::fs::create_dir_all(std::path::Path::new(&gen_path).parent().unwrap()).unwrap();
    std::fs::write(&gen_path, b"1").unwrap();
    crate::services::discord::tmux::advance_watcher_confirmed_end(
        &shared,
        &provider,
        channel_id,
        session,
        body.len() as u64,
        "turn_identity_tests:long_chunk_delivery_fingerprint_refuses_phantom_rerelay_4081",
    );
    crate::services::discord::outbound::delivery_record::record_long_chunk_terminal_delivery(
        &shared,
        &provider,
        channel_id,
        channel_id,
        Some(session),
        (0, body.len() as u64),
        Some(9_4081),
        &body,
        None,
    );

    assert_eq!(
        watcher_direct_terminal_response_decision(
            &provider,
            channel_id,
            33,
            session,
            None,
            body.len() as u64,
            false,
            &body,
        ),
        WatcherDirectTerminalResponseDecision::RefusedDegenerateDuplicate,
        "confirmed long-chunk body fingerprint must block phantom re-relay under a degenerate key"
    );
}

fn watcher_long_chunk_identity(
    shared: &crate::services::discord::SharedData,
    channel: poise::serenity_prelude::ChannelId,
    tmux_session_name: &str,
    user_msg_id: u64,
) -> super::super::terminal_long_chunks::WatcherDeliveryIdentity {
    let lease_key = crate::services::discord::DeliveryLeaseKey::new_for_site(
        channel,
        33,
        user_msg_id,
        None,
        None,
        "turn_identity_tests.watcher_long_chunk",
    );
    super::super::terminal_long_chunks::watcher_delivery_identity(
        crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(
            tmux_session_name,
        ),
        shared.relay_frontier_token(channel).reset_incarnation,
        Some(&lease_key),
    )
}

#[test]
fn watcher_long_chunk_a_range_is_not_stamped_as_replacement_b_4911() {
    let temp = tempfile::TempDir::new().expect("temp runtime root");
    let _root_guard = crate::config::set_agentdesk_root_for_test(temp.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let channel = poise::serenity_prelude::ChannelId::new(7_491_201);
    let tmux = "AgentDesk-codex-phase-a-r7-same-name";
    let a_user_msg_id = 7_491_210;
    let b_user_msg_id = 7_491_220;
    let a_body = "byte-identical long response";

    let generation_path = crate::services::tmux_common::session_temp_path(tmux, "generation");
    std::fs::create_dir_all(std::path::Path::new(&generation_path).parent().unwrap()).unwrap();
    std::fs::write(&generation_path, "outgoing-a-g1").unwrap();
    filetime::set_file_mtime(
        &generation_path,
        filetime::FileTime::from_unix_time(1_700_491_201, 123),
    )
    .unwrap();
    let generation_a =
        crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(tmux);
    let identity_a = watcher_long_chunk_identity(&shared, channel, tmux, a_user_msg_id);
    let coord = shared.tmux_relay_coord(channel);
    coord
        .confirmed_end_generation_mtime_ns
        .store(generation_a, std::sync::atomic::Ordering::Release);
    coord
        .confirmed_end_offset
        .store(128, std::sync::atomic::Ordering::Release);

    // Same-name replacement B resets the shared frontier after A captured G1,
    // but before A enters the durable record lock.
    std::fs::write(&generation_path, "replacement-b-g2").unwrap();
    filetime::set_file_mtime(
        &generation_path,
        filetime::FileTime::from_unix_time(1_700_491_202, 123),
    )
    .unwrap();
    let generation_b =
        crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(tmux);
    assert_ne!(generation_a, generation_b);
    assert!(coord.reset_confirmed_frontier(128, 0));
    crate::services::discord::tmux::advance_watcher_confirmed_end(
        &shared,
        &provider,
        channel,
        tmux,
        256,
        "turn_identity_tests:same_name_replacement_b",
    );
    let b_frontier = crate::services::discord::outbound::delivery_record::DeliveredCommit {
        range: (128, 256),
        generation_mtime_ns: generation_b,
        attempts: 2,
        panel_msg_id: Some(7_491_222),
        panel_channel_id: Some(channel.get()),
    };
    crate::services::discord::outbound::delivery_record::write_delivered_frontier(
        &provider,
        channel.get(),
        tmux,
        b_frontier.clone(),
    )
    .expect("seed replacement B whole frontier");
    let mut inflight_b = state_with_offsets(b_user_msg_id, tmux, Some(128), 256);
    inflight_b.channel_id = channel.get();
    inflight_b.watcher_owner_channel_id = Some(channel.get());
    inflight_b.logical_channel_id = Some(channel.get());
    inflight_b.current_msg_id = 7_491_222;
    crate::services::discord::inflight::save_inflight_state(&inflight_b)
        .expect("seed replacement B inflight");

    super::super::terminal_long_chunks::record_watcher_terminal_delivery(
        crate::services::discord::tmux::WatcherDeliveryTarget {
            shared: &shared,
            provider: &provider,
            channel_id: channel,
            tmux_session_name: tmux,
        },
        identity_a,
        (0, 128),
        Some(7_491_202),
        a_body,
    );
    let record =
        crate::services::discord::outbound::delivery_record::read_record(&provider, channel.get())
            .expect("replacement B record survives delayed A");
    assert_eq!(record.delivered_frontier, Some(b_frontier));
    assert!(record.confirmed_deliveries.is_empty());
    assert!(record.recent_delivered_contents.is_empty());
    let settled = crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
        &provider,
        channel.get(),
    );
    assert!(!settled.contains(&a_user_msg_id));
    assert!(!settled.contains(&b_user_msg_id));
    assert!(
        !crate::services::discord::outbound::delivery_record::recent_delivered_content_matches(
            &provider, channel, tmux, a_body,
        ),
        "rejected A must not leave a G2 fingerprint that suppresses byte-identical B"
    );
}

/// #3016 (codex B1): the call-site guard proof. In the stale-newer-turn
/// scenario the watcher MUST skip `finish_restored_watcher_active_turn`
/// because `pinned_finalize_user_msg_id` would return 0 and an id-0
/// `Complete` would collapse onto the newer live turn (see
/// `turn_finalizer::tests::stale_completion_skips_finalize_no_id0_collapse`).
/// This asserts the two predicates the call site relies on line up:
///   1. `committed_completion_is_stale_for_newer_turn` is TRUE (→ guard skips
///      the finalize), AND
///   2. `pinned_finalize_user_msg_id` is 0 for the SAME snapshot (→ the id
///      that WOULD have been submitted is the unsafe channel-collapse id),
/// so "stale" ⇔ "id 0" ⇔ "skip" by construction.
#[test]
fn stale_completion_skips_finalize_no_id0_collapse() {
    let session = "AgentDesk-codex-adk-cdx";
    // A NEWER same-session turn (id 999) that started AT/AFTER this range
    // (turn_start_offset 50 >= current_offset 50). This is the late-read
    // inflight a follow-up turn rewrote onto disk before this stale pass.
    let newer = state_with_offsets(999, session, Some(50), 50);

    // (1) Guard predicate: stale → the call site skips the finalize entirely.
    assert!(
        committed_completion_is_stale_for_newer_turn(Some(&newer), Some(&newer), session, 50),
        "newer same-session turn at/after the range must be classified stale so the \
             call site skips finish_restored_watcher_active_turn"
    );

    // (2) The id that WOULD have been submitted is 0 — the unsafe
    // channel-collapse id proven hazardous in the turn_finalizer test.
    assert_eq!(
        pinned_finalize_user_msg_id(Some(&newer), session, 50),
        0,
        "stale newer turn pins to 0 — submitting Complete with this id would \
             collapse onto the newer live ledger entry (wrong-turn finalize)"
    );
}

// #3142 test scaffolding: build a snapshot at given offsets that ALSO carries
// an anchor/external identity (injected_prompt_message_id and/or
// ExternalInput turn_source). `state_with_offsets` cannot set those fields, so
// mutate them directly (all pub).
fn state_with_anchor(
    user_msg_id: u64,
    tmux_session_name: &str,
    turn_start_offset: Option<u64>,
    last_offset: u64,
    injected_prompt_message_id: Option<u64>,
    external_input: bool,
) -> InflightTurnState {
    let mut state = state_with_offsets(
        user_msg_id,
        tmux_session_name,
        turn_start_offset,
        last_offset,
    );
    state.injected_prompt_message_id = injected_prompt_message_id;
    if external_input {
        state.turn_source = crate::services::discord::inflight::TurnSource::ExternalInput;
    }
    state
}

// #3142 consumer-1 (dispatch finalization). The call site at the
// `else if let Some(did) = resolved_did.as_deref().filter(|_| !stale)` arm
// falls through to the `else => true` no-finalize arm when stale. Pure
// predicate alignment: stale → skip; in-range → run.
#[test]
fn dispatch_finalization_skips_when_stale() {
    let session = "AgentDesk-codex-adk-cdx";
    // (a) newer id!=0 snapshot → stale true → dispatch finalize skipped.
    let newer = state_with_offsets(999, session, Some(50), 50);
    assert!(committed_completion_is_stale_for_newer_turn(
        None,
        Some(&newer),
        session,
        50
    ));
    // (b) common case: in-range turn → stale false → finalize runs.
    let in_range = state_with_offsets(700, session, Some(10), 10);
    assert!(!committed_completion_is_stale_for_newer_turn(
        Some(&in_range),
        Some(&in_range),
        session,
        50
    ));
}

// #3099: a TUI-injected task-notification turn completes with an inflight
// whose `user_msg_id == 0`; the `⏳ → ✅` reaction block skips it (no real
// anchored user message), so it must route to the anchor-lifecycle cleanup
// that removes `⏳` from the injected notify-bot message itself.
#[test]
fn watcher_external_input_user_msg_zero_needs_anchor_cleanup() {
    let mut external = state_for_turn(0, "AgentDesk-claude-adk-cc");
    external.turn_source = crate::services::discord::inflight::TurnSource::ExternalInput;
    assert!(watcher_inflight_needs_anchor_lifecycle_cleanup(&external));

    // A rebind_origin synthetic (also user_msg_id == 0) likewise needs it.
    let mut rebind = state_for_turn(0, "AgentDesk-claude-adk-cc");
    rebind.turn_source = crate::services::discord::inflight::TurnSource::ExternalInput;
    rebind.rebind_origin = true;
    assert!(watcher_inflight_needs_anchor_lifecycle_cleanup(&rebind));
}

#[test]
fn tui_status_panel_bind_skipped_panel_already_set_deletes_and_adopts_owned() {
    // #3077 codex P2 #2: the inflight row already carries a DIFFERENT panel id
    // (observed under the bind's flock). Our just-sent panel is a duplicate and
    // must be deleted, never adopted as our handle. The decision must surface
    // the row's CURRENT owned id so the caller adopts the real panel instead of
    // the (possibly stale) pre-bind snapshot.
    let decision = resolve_tui_status_panel_bind_decision(
        crate::services::discord::inflight::StatusPanelBindOutcome::SkippedPanelAlreadySet(4242),
    );
    assert!(decision.delete_sent_panel);
    assert!(!decision.adopt_sent_panel);
    assert_eq!(decision.owned_panel_id, Some(4242));
}

#[test]
fn watcher_external_input_for_session_requires_session_match() {
    // #3003 codex P2 r2: an ExternalInput inflight for a *different* tmux
    // session in the same channel must not trigger panel creation here.
    let mut external = state_for_turn(0, "AgentDesk-codex-adk-cdx");
    external.turn_source = crate::services::discord::inflight::TurnSource::ExternalInput;
    external.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
    assert!(watcher_inflight_is_external_input_for_session(
        Some(&external),
        "AgentDesk-codex-adk-cdx"
    ));
    assert!(!watcher_inflight_is_external_input_for_session(
        Some(&external),
        "AgentDesk-codex-adk-cdx-other"
    ));

    // #3003 codex P2 r25: an external-input turn owned by the session-bound
    // relay (not the watcher) must NOT enter the watcher panel path.
    let mut session_bound = state_for_turn(0, "AgentDesk-codex-adk-cdx");
    session_bound.turn_source = crate::services::discord::inflight::TurnSource::ExternalInput;
    session_bound.set_relay_owner_kind(
        crate::services::discord::inflight::RelayOwnerKind::SessionBoundRelay,
    );
    assert!(!watcher_inflight_is_external_input_for_session(
        Some(&session_bound),
        "AgentDesk-codex-adk-cdx"
    ));

    // Managed turn on the matching session is still not external input.
    let managed = state_for_turn(100, "AgentDesk-codex-adk-cdx");
    assert!(!watcher_inflight_is_external_input_for_session(
        Some(&managed),
        "AgentDesk-codex-adk-cdx"
    ));
    assert!(!watcher_inflight_is_external_input_for_session(
        None,
        "AgentDesk-codex-adk-cdx"
    ));
}

// Regression guard: broadening panel eligibility must NOT leak into the
// shared external-input predicate that backs the delivery lease and the
// ⏳ anchor lifecycle (#3164/#3174). A MonitorTriggered turn stays false there.
#[test]
fn watcher_external_input_predicate_excludes_monitor_turn() {
    let mut monitor = state_for_turn(0, "AgentDesk-claude-monitor-relay");
    monitor.turn_source = crate::services::discord::inflight::TurnSource::MonitorTriggered;
    assert!(!watcher_inflight_represents_external_input(Some(&monitor)));
}

// #4370 (codex r3 #1). The re-adopted-mailbox ledger's FINISHED stamp is a
// committed-output branch, so it must take the id==0-INCLUSIVE staleness guard.
//
// An injected / task-notification turn has `user_msg_id == 0`. It can be
// re-adopted across a dcserver restart, so it CAN own a ledger entry. If the
// stamp were gated only on the id!=0 `committed_completion_is_stale_for_newer_turn`,
// a pass merely flushing an OLDER turn's trailing output would stamp FINISHED on
// that still-producing id-0 turn — after which an absent-row aged reclaim would
// steal it, losing its prose and suppressing its footer. That is exactly the bug
// class #4370 fixes, in reverse.
#[test]
fn readopted_finish_mark_refuses_a_live_id0_newer_turn() {
    let session = "AgentDesk-codex-adk-cdx";

    // A NEWER, still-producing id-0 injected turn starting at/after this range.
    let newer_injected = state_with_anchor(0, session, Some(50), 50, Some(4242), false);

    let completion_stale =
        committed_completion_is_stale_for_newer_turn(None, Some(&newer_injected), session, 50);
    let anchor_stale =
        committed_anchor_cleanup_is_stale_for_newer_turn(None, Some(&newer_injected), session, 50);

    assert!(
        !completion_stale,
        "the id!=0 predicate deliberately ignores an id-0 newer turn (#3142)"
    );
    assert!(
        anchor_stale,
        "the id==0-inclusive sibling must catch the injected newer turn"
    );
    assert!(
        !readopted_finish_mark_allowed(completion_stale, anchor_stale),
        "a still-producing id-0 newer turn must NEVER be stamped FINISHED"
    );

    // Normal completion — no newer turn on either predicate — still stamps.
    assert!(readopted_finish_mark_allowed(false, false));
    // An id!=0 newer turn trips both predicates and is likewise refused.
    assert!(!readopted_finish_mark_allowed(true, true));
}
