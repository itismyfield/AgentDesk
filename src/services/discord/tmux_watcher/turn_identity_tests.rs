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
fn pinned_finalizer_turn_id_uses_synthetic_identity_for_zero_user_msg_id() {
    let mut state = state_with_offsets(0, "AgentDesk-codex-adk-cdx", Some(10), 10);
    state.finalizer_turn_id = 1_234_567;
    assert_eq!(
        pinned_finalizer_turn_id(Some(&state), "AgentDesk-codex-adk-cdx", 50),
        1_234_567
    );
    assert_eq!(
        pinned_finalizer_turn_id(Some(&state), "AgentDesk-codex-adk-cdx", 10),
        0
    );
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

#[test]
fn watcher_legacy_short_and_long_same_generation_reset_reject_delayed_record_4911() {
    let temp = tempfile::TempDir::new().expect("temp runtime root");
    let _root_guard = crate::config::set_agentdesk_root_for_test(temp.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let channel = poise::serenity_prelude::ChannelId::new(7_491_301);
    let tmux = "AgentDesk-codex-phase-a-r8-same-generation";
    let a_user_msg_id = 7_491_310;
    let a_body = "delayed legacy body";

    let generation_path = crate::services::tmux_common::session_temp_path(tmux, "generation");
    std::fs::create_dir_all(std::path::Path::new(&generation_path).parent().unwrap()).unwrap();
    std::fs::write(&generation_path, "same-generation").unwrap();
    filetime::set_file_mtime(
        &generation_path,
        filetime::FileTime::from_unix_time(1_700_491_301, 123),
    )
    .unwrap();
    let generation =
        crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(tmux);
    let coord = shared.tmux_relay_coord(channel);
    coord
        .confirmed_end_generation_mtime_ns
        .store(generation, std::sync::atomic::Ordering::Release);
    coord
        .confirmed_end_offset
        .store(128, std::sync::atomic::Ordering::Release);
    let identity_a = watcher_long_chunk_identity(&shared, channel, tmux, a_user_msg_id);

    assert!(coord.reset_confirmed_frontier(128, 0));
    crate::services::discord::tmux::advance_watcher_confirmed_end(
        &shared,
        &provider,
        channel,
        tmux,
        64,
        "turn_identity_tests:same_generation_replacement_b",
    );
    let b_frontier = crate::services::discord::outbound::delivery_record::DeliveredCommit {
        range: (0, 64),
        generation_mtime_ns: generation,
        attempts: 1,
        panel_msg_id: Some(7_491_302),
        panel_channel_id: Some(channel.get()),
    };
    crate::services::discord::outbound::delivery_record::write_delivered_frontier(
        &provider,
        channel.get(),
        tmux,
        b_frontier.clone(),
    )
    .expect("seed same-generation replacement frontier");
    crate::services::discord::outbound::delivery_record::record_delivered_content_fingerprint(
        &provider,
        channel,
        tmux,
        "replacement legacy body",
    );

    for anchor in [7_491_303, 7_491_304] {
        let proof = super::super::terminal_long_chunks::WatcherTerminalDeliveryProof {
            anchor_msg_id: Some(poise::serenity_prelude::MessageId::new(anchor)),
            raw_body: a_body.to_string(),
        };
        // #5071 T1 S3a: `commit_legacy_watcher_delivery` now returns the guarded
        // result; `legacy_watcher_delivery_committed` is the unchanged predicate
        // this assertion always meant.
        assert!(
            !super::super::terminal_long_chunks::legacy_watcher_delivery_committed(
                super::super::terminal_long_chunks::commit_legacy_watcher_delivery(
                    crate::services::discord::tmux::WatcherDeliveryTarget {
                        shared: &shared,
                        provider: &provider,
                        channel_id: channel,
                        tmux_session_name: tmux,
                    },
                    identity_a,
                    (0, 128),
                    Some(&proof),
                )
            ),
            "legacy short and long landed POSTs both settle stale without advancing"
        );
    }
    assert_eq!(
        coord
            .confirmed_end_offset
            .load(std::sync::atomic::Ordering::Acquire),
        64
    );
    let record =
        crate::services::discord::outbound::delivery_record::read_record(&provider, channel.get())
            .expect("replacement record survives delayed A");
    assert_eq!(record.delivered_frontier, Some(b_frontier));
    assert_eq!(record.recent_delivered_contents.len(), 1);
    assert!(
        crate::services::discord::outbound::delivery_record::recent_delivered_content_matches(
            &provider,
            channel,
            tmux,
            "replacement legacy body",
        )
    );
    assert!(
        !crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
            &provider,
            channel.get(),
        )
        .contains(&a_user_msg_id)
    );
    assert!(
        !crate::services::discord::outbound::delivery_record::recent_delivered_content_matches(
            &provider, channel, tmux, a_body,
        )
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

// #3142 (EPIC, follow-up to #3141). The committed-output anchor-cleanup
// branches act on a `user_msg_id == 0` external-input / injected-anchor newer
// turn that the id!=0 `committed_completion_is_stale_for_newer_turn`
// deliberately excludes. `committed_anchor_cleanup_is_stale_for_newer_turn` is
// the id==0-inclusive sibling for those branches. This matrix mirrors
// `committed_completion_stale_for_newer_turn_matrix` and locks the divergence.
#[test]
fn committed_anchor_cleanup_stale_for_newer_turn_matrix() {
    let session = "AgentDesk-codex-adk-cdx";

    // (a) id!=0 newer turn after range (start 50 >= current 50) → true.
    let newer_id = state_with_offsets(800, session, Some(50), 50);
    assert!(committed_anchor_cleanup_is_stale_for_newer_turn(
        None,
        Some(&newer_id),
        session,
        50
    ));

    // (b) id==0 + injected_prompt_message_id newer after range → true.
    // THE new coverage: assert the id!=0 sibling returns FALSE on the SAME
    // state, locking the divergence.
    let newer_injected = state_with_anchor(0, session, Some(50), 50, Some(4242), false);
    assert!(committed_anchor_cleanup_is_stale_for_newer_turn(
        None,
        Some(&newer_injected),
        session,
        50
    ));
    assert!(
        !committed_completion_is_stale_for_newer_turn(None, Some(&newer_injected), session, 50),
        "id!=0 sibling must NOT classify an id==0 injected newer turn as stale"
    );

    // (c) id==0 + ExternalInput turn_source newer after range → true.
    let newer_external = state_with_anchor(0, session, Some(50), 50, None, true);
    assert!(committed_anchor_cleanup_is_stale_for_newer_turn(
        None,
        Some(&newer_external),
        session,
        50
    ));
    assert!(!committed_completion_is_stale_for_newer_turn(
        None,
        Some(&newer_external),
        session,
        50
    ));

    // (d) this/older turn (start 10 < 50), any id → false.
    let in_range_id = state_with_offsets(700, session, Some(10), 10);
    assert!(!committed_anchor_cleanup_is_stale_for_newer_turn(
        Some(&in_range_id),
        Some(&in_range_id),
        session,
        50
    ));
    let in_range_injected = state_with_anchor(0, session, Some(10), 10, Some(4243), false);
    assert!(!committed_anchor_cleanup_is_stale_for_newer_turn(
        Some(&in_range_injected),
        Some(&in_range_injected),
        session,
        50
    ));

    // (e) wrong session, even though newer → false.
    let other_session = state_with_anchor(
        0,
        "AgentDesk-codex-adk-cdx-fresh",
        Some(50),
        50,
        Some(9),
        true,
    );
    assert!(!committed_anchor_cleanup_is_stale_for_newer_turn(
        None,
        Some(&other_session),
        session,
        50
    ));

    // (f) None / None → false.
    assert!(!committed_anchor_cleanup_is_stale_for_newer_turn(
        None, None, session, 50
    ));

    // (g) id==0 + no anchor + no external (plain empty newer row) → false:
    // the anchor-relevance disjunct gates it out.
    let empty_newer = state_with_anchor(0, session, Some(50), 50, None, false);
    assert!(!committed_anchor_cleanup_is_stale_for_newer_turn(
        None,
        Some(&empty_newer),
        session,
        50
    ));

    // (h) only inflight_before_relay newer (state older) → true; and vice-versa.
    assert!(committed_anchor_cleanup_is_stale_for_newer_turn(
        Some(&newer_injected),
        Some(&in_range_id),
        session,
        50
    ));
    assert!(committed_anchor_cleanup_is_stale_for_newer_turn(
        Some(&in_range_id),
        Some(&newer_injected),
        session,
        50
    ));

    // (i) turn_start_offset=None fallback to last_offset parity.
    let no_start_after = state_with_anchor(0, session, None, 50, Some(7), false);
    assert!(committed_anchor_cleanup_is_stale_for_newer_turn(
        None,
        Some(&no_start_after),
        session,
        50
    ));
    let no_start_before = state_with_anchor(0, session, None, 10, Some(7), false);
    assert!(!committed_anchor_cleanup_is_stale_for_newer_turn(
        None,
        Some(&no_start_before),
        session,
        50
    ));
}

// #3142 consumer-4 (status-panel ADOPT + EDIT gate). codex review found a
// residual aliasing gap: the completion IDENTITY is offset-pinned (covered
// above), but the adopt site (L8328) and the EDIT/finalize site (L10063)
// were NOT gated, so the older committed range could still pull
// `status_message_id` from a stale NEWER pre-relay snapshot and EDIT that
// newer turn's panel. Both sites now gate on
// `!committed_anchor_cleanup_is_stale_for_newer_turn(inflight_before_relay,
// None, session, current_offset)`. This test exercises:
//   (a) stale newer turn (incl. id==0 external/injected) → NOT adopted, NOT
//       edited;
//   (b) in-range id==0 watcher-direct turn → STILL adopts + edits (the
//       over-suppression guard: gate keys off OFFSET staleness, not pinned==0,
//       so the common id==0 case is NOT suppressed);
//   (c) in-range id!=0 normal turn → unchanged (adopts + edits).
#[test]
fn status_panel_adopt_and_edit_gate_is_turn_aliasing_safe() {
    let session = "AgentDesk-codex-adk-cdx";

    // Mirror the call-site predicate exactly: pre-relay snapshot + None second
    // arg + the function-level current_offset.
    let gate_skips = |inflight: Option<&InflightTurnState>, current: u64| -> bool {
        committed_anchor_cleanup_is_stale_for_newer_turn(inflight, None, session, current)
    };

    // Model the adopt site: a status_panel_msg_id is pulled from the snapshot's
    // status_message_id ONLY when the gate does NOT skip.
    let adopt = |inflight: &InflightTurnState, current: u64| -> Option<serenity::MessageId> {
        let mut placeholder: Option<serenity::MessageId> = None;
        let mut placeholder_from_restored = false;
        let mut status_panel: Option<serenity::MessageId> = None;
        if !gate_skips(Some(inflight), current) {
            adopt_watcher_terminal_message_ids_from_inflight(
                &mut placeholder,
                &mut placeholder_from_restored,
                &mut status_panel,
                inflight,
                session,
            );
        }
        status_panel
    };

    let with_panel = |mut state: InflightTurnState, panel: u64| -> InflightTurnState {
        state.status_message_id = Some(panel);
        state
    };

    // (a-i) stale newer id!=0 turn (start 50 >= current 50): owns panel 5550.
    // Gate skips → not adopted, not edited.
    let newer_id = with_panel(state_with_offsets(800, session, Some(50), 50), 5550);
    assert!(
        gate_skips(Some(&newer_id), 50),
        "newer id!=0 → EDIT gate skips"
    );
    assert_eq!(
        adopt(&newer_id, 50),
        None,
        "newer id!=0 → panel NOT adopted"
    );

    // (a-ii) stale newer id==0 EXTERNAL-input turn: owns panel 5551. The id!=0
    // sibling would MISS this; the anchor variant catches it.
    let newer_ext = with_panel(
        state_with_anchor(0, session, Some(50), 50, None, true),
        5551,
    );
    assert!(gate_skips(Some(&newer_ext), 50));
    assert!(
        !committed_completion_is_stale_for_newer_turn(Some(&newer_ext), None, session, 50),
        "id!=0 sibling MISSES the id==0 external panel owner — anchor variant required"
    );
    assert_eq!(
        adopt(&newer_ext, 50),
        None,
        "newer id==0 external → panel NOT adopted"
    );

    // (a-iii) stale newer id==0 INJECTED turn: owns panel 5552 → not adopted.
    let newer_inj = with_panel(
        state_with_anchor(0, session, Some(50), 50, Some(4242), false),
        5552,
    );
    assert!(gate_skips(Some(&newer_inj), 50));
    assert_eq!(adopt(&newer_inj, 50), None);

    // (b) OVER-SUPPRESSION GUARD: in-range id==0 watcher-direct turn
    // (start 10 < current 50, user_msg_id==0). pinned==0 here (ambiguous), but
    // the OFFSET gate is FALSE → STILL adopts + edits its panel 6660.
    let in_range_id0 = with_panel(state_with_offsets(0, session, Some(10), 10), 6660);
    assert!(
        !gate_skips(Some(&in_range_id0), 50),
        "in-range id==0 watcher-direct → EDIT gate must NOT skip (not over-suppressed)"
    );
    assert_eq!(
        adopt(&in_range_id0, 50),
        Some(serenity::MessageId::new(6660)),
        "in-range id==0 watcher-direct → panel STILL adopted"
    );

    // (c) in-range id!=0 normal turn → unchanged: adopts + edits panel 7770.
    let in_range_id = with_panel(state_with_offsets(700, session, Some(10), 10), 7770);
    assert!(!gate_skips(Some(&in_range_id), 50));
    assert_eq!(
        adopt(&in_range_id, 50),
        Some(serenity::MessageId::new(7770)),
        "in-range id!=0 normal → panel adopted as today"
    );

    // (d) no pre-relay snapshot → gate false (no-op): nothing to adopt anyway.
    assert!(!gate_skips(None, 50));
}

#[test]
fn tui_status_panel_bind_guard_mismatch_deletes_and_disowns() {
    let decision = resolve_tui_status_panel_bind_decision(
        crate::services::discord::inflight::StatusPanelBindOutcome::GuardMismatch,
    );
    assert!(decision.delete_sent_panel);
    assert!(!decision.adopt_sent_panel);
    // No owned id to adopt → handle left unset (safe).
    assert_eq!(decision.owned_panel_id, None);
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

#[test]
fn watcher_identity_refreshes_for_next_turn_on_same_long_lived_session() {
    let first = state_for_turn(100, "AgentDesk-codex-adk-cdx");
    let second = state_for_turn(200, "AgentDesk-codex-adk-cdx");
    let mut identity = matching_watcher_turn_identity(Some(&first), "AgentDesk-codex-adk-cdx");
    assert_eq!(identity.as_ref().unwrap().user_msg_id, 100);

    identity = matching_watcher_turn_identity(Some(&second), "AgentDesk-codex-adk-cdx");

    assert_eq!(identity.unwrap().user_msg_id, 200);
}

#[test]
fn pinned_delivery_lease_key_id0_without_offset_acquires_and_commits_delivery() {
    let temp = tempfile::TempDir::new().expect("temp runtime root");
    let _root_guard = crate::config::set_agentdesk_root_for_test(temp.path());

    let session = "AgentDesk-codex-adk-cdx";
    let channel_id = poise::serenity_prelude::ChannelId::new(7_204);
    let mut state = state_with_offsets(0, session, None, 0);
    state.started_at = "2026-07-03T06:00:00Z".to_string();

    let key = pinned_delivery_lease_key(channel_id, 33, Some(&state), session, 50, 0);
    let cell = crate::services::discord::DeliveryLeaseCell::new(channel_id);
    let holder = crate::services::discord::LeaseHolder::Watcher { instance_id: 77 };
    let acquired = cell.try_acquire(
        key.clone(),
        holder,
        0,
        50,
        crate::services::discord::lease_now_ms().saturating_add(1_000),
    );
    let watcher_will_direct_send = true;
    let cutover_short_replace = false;
    let watcher_lease_b2_skip =
        watcher_will_direct_send && 50 > 0 && !acquired && !cutover_short_replace;

    assert!(
        acquired,
        "degenerate id-0 watcher key must acquire instead of fail-closing"
    );
    assert!(
        !watcher_lease_b2_skip,
        "B2-skip must stay false when this watcher acquired the degenerate residual id-0 key"
    );
    assert!(
        cell.commit(
            holder,
            key.clone(),
            0,
            50,
            crate::services::discord::LeaseOutcome::Delivered,
        ),
        "acquired watcher path can commit the delivered range"
    );
    assert!(cell.release(holder, key, 0, 50));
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
fn watcher_does_not_adopt_synthetic_headless_persisted_panel() {
    // #3003 codex P2 r3: a synthetic headless id must not be adopted as a
    // real Discord message (>= 8e18 is the synthetic range).
    let mut state = state_for_turn(0, "AgentDesk-codex-adk-cdx");
    state.status_message_id = Some(8_000_000_000_000_000_001);
    assert_eq!(
        watcher_persisted_status_panel_msg_id(Some(&state), "AgentDesk-codex-adk-cdx"),
        None
    );
}

// status-panel-v2: the synthetic monitor/self-paced-loop turn
// (`TurnSource::MonitorTriggered`, made watcher-relay-owned by
// `ensure_monitor_auto_turn_inflight`) must be panel-eligible for its own
// tmux session — but only when the watcher owns the relay and the session
// matches, mirroring the external-input guard.
#[test]
fn watcher_panel_eligible_for_session_includes_monitor_turn() {
    let mut monitor = state_for_turn(0, "AgentDesk-claude-monitor-relay");
    monitor.turn_source = crate::services::discord::inflight::TurnSource::MonitorTriggered;
    monitor.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
    assert!(watcher_inflight_is_panel_eligible_for_session(
        Some(&monitor),
        "AgentDesk-claude-monitor-relay"
    ));

    // relay_owner=None (the pre-fix synthetic shape) is NOT watcher-owned, so
    // the panel guard rejects it.
    let mut owner_none = state_for_turn(0, "AgentDesk-claude-monitor-relay");
    owner_none.turn_source = crate::services::discord::inflight::TurnSource::MonitorTriggered;
    owner_none.set_relay_owner_kind(
        crate::services::discord::inflight::RelayOwnerKind::SessionBoundRelay,
    );
    assert!(!watcher_inflight_is_panel_eligible_for_session(
        Some(&owner_none),
        "AgentDesk-claude-monitor-relay"
    ));

    // Wrong session must not adopt the monitor panel.
    assert!(!watcher_inflight_is_panel_eligible_for_session(
        Some(&monitor),
        "AgentDesk-claude-monitor-relay-other"
    ));

    // A plain managed turn is never panel-eligible via this path.
    let mut managed = state_for_turn(100, "AgentDesk-claude-monitor-relay");
    managed.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
    assert!(!watcher_inflight_is_panel_eligible_for_session(
        Some(&managed),
        "AgentDesk-claude-monitor-relay"
    ));
}
