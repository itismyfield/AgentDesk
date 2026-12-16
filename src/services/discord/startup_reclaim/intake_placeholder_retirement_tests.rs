use super::*;

#[test]
fn old_and_processing_intake_placeholders_share_exact_orphan_cleanup_guards() {
    let now = 1_700_000_000;
    let old = now - ORPHAN_PLACEHOLDER_MIN_AGE_SECS - 1;
    for content in ["...", "⠋ 계속 처리 중"] {
        let protected = HashSet::from([9001]);
        assert!(is_orphan_placeholder_candidate(
            7, 7, content, 9002, old, now, &protected
        ));
        for (author, message, changed) in [(8, 9002, old), (7, 9001, old), (7, 9002, old + 1)] {
            assert!(!is_orphan_placeholder_candidate(
                author, 7, content, message, changed, now, &protected
            ));
        }
    }
}

#[test]
fn intake_retirement_does_not_turn_prose_or_other_spinners_into_orphan_candidates() {
    let now = 1_700_000_000;
    let old = now - ORPHAN_PLACEHOLDER_MIN_AGE_SECS - 1;
    for content in [
        "…",
        " ... ",
        "⠋ 계속 처리 중\nanswer",
        "answer ⠋ 계속 처리 중",
        "⠙ 계속 처리 중",
    ] {
        assert!(!is_orphan_placeholder_candidate(
            7,
            7,
            content,
            9002,
            old,
            now,
            &HashSet::new()
        ));
    }
}

#[tokio::test]
async fn runtime_hygiene_startup_reclaim_keeps_uncertain_pending_start_owners() {
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::services::discord::{inflight, runtime_store, tui_direct_pending_start};
    use axum::http::Method;
    use std::fs;

    const CHANNEL: u64 = 23;
    const BOT: u64 = 7;
    const SNAPSHOT_OWNER: u64 = 101;
    const LATE_OWNER: u64 = 102;
    const UNREADABLE: u64 = 103;
    const MALFORMED: u64 = 104;
    const MISMATCHED: u64 = 105;
    const UNOWNED: u64 = 106;
    const OTHER_ANCHOR: u64 = 107;
    const ABORT_OWNER: u64 = 108;
    const QUARANTINED_ABORT: u64 = 109;
    const LATE_INFLIGHT: u64 = 110;
    const NOW: i64 = 1_700_000_000;

    let root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let pending_root = runtime_store::tui_direct_pending_start_root().unwrap();
    fs::create_dir_all(&pending_root).unwrap();
    let path = |anchor| pending_root.join(format!("{}_{CHANNEL}_{anchor}.json", provider.as_str()));
    let record = |anchor| {
        serde_json::to_vec(&tui_direct_pending_start::TuiDirectPendingStart {
            provider: provider.as_str().into(),
            channel_id: CHANNEL,
            anchor_message_id: anchor,
            ..Default::default()
        })
        .unwrap()
    };
    fs::write(path(SNAPSHOT_OWNER), record(SNAPSHOT_OWNER)).unwrap();
    fs::create_dir(path(UNREADABLE)).unwrap();
    fs::write(path(MALFORMED), "{invalid json").unwrap();
    fs::write(path(MISMATCHED), record(OTHER_ANCHOR)).unwrap();
    let plan = reclaim_scan_plan_from_rows(
        Vec::new(),
        tui_direct_pending_start::load_all(),
        Vec::new(),
        &provider,
        NOW,
    );
    assert_eq!(
        plan.protected_message_ids,
        HashSet::from([SNAPSHOT_OWNER, OTHER_ANCHOR])
    );
    let abort_root = runtime_store::tui_direct_abort_marker_root().unwrap();
    fs::create_dir_all(&abort_root).unwrap();
    let abort_path =
        |anchor| abort_root.join(format!("{}_{CHANNEL}_{anchor}.json", provider.as_str()));
    let marker = serde_json::json!({
        "provider": provider.as_str(),
        "channel_id": CHANNEL,
        "anchor_message_id": ABORT_OWNER,
        "tmux_session_name": "test-session",
        "aborted_at_ms": NOW as u64 * 1000,
    });
    fs::write(
        abort_path(ABORT_OWNER),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    fs::write(
        abort_path(QUARANTINED_ABORT).with_extension("json.bad"),
        "{invalid json",
    )
    .unwrap();

    let messages: Vec<_> = [
        SNAPSHOT_OWNER,
        LATE_OWNER,
        UNREADABLE,
        MALFORMED,
        MISMATCHED,
        ABORT_OWNER,
        QUARANTINED_ABORT,
        LATE_INFLIGHT,
        UNOWNED,
    ]
    .into_iter()
    .map(|id| message_json(id, CHANNEL, BOT, "...", "2020-01-01T00:00:00Z"))
    .collect();
    let late_path = path(LATE_OWNER);
    let late_record = record(LATE_OWNER);
    let row = inflight::InflightTurnState::new(
        provider.clone(),
        CHANNEL,
        None,
        0,
        0,
        LATE_INFLIGHT,
        "prompt".to_owned(),
        None,
        None,
        None,
        None,
        0,
    );
    let row_path = inflight::inflight_state_path(
        &runtime_store::discord_inflight_root().unwrap(),
        &provider,
        CHANNEL,
    );
    fs::create_dir_all(row_path.parent().unwrap()).unwrap();
    let row_bytes = serde_json::to_vec(&row).unwrap();
    let page = serde_json::Value::Array(messages);
    let channel_messages = format!("/channels/{CHANNEL}/messages");
    let discord = MockDiscord::start_with(Arc::new(move |method, path| {
        if method == Method::GET && path.ends_with(&channel_messages) {
            fs::write(&late_path, &late_record).unwrap();
            fs::write(&row_path, &row_bytes).unwrap();
            Some((200, page.clone()))
        } else {
            None
        }
    }))
    .await;

    let shared = crate::services::discord::make_shared_data_for_tests();
    let deleted = reclaim_orphan_placeholders(
        &discord.http,
        &shared,
        &provider,
        CHANNEL,
        BOT,
        NOW,
        &plan.protected_message_ids,
    )
    .await;

    assert!(
        path(LATE_OWNER).is_file(),
        "the page introduced a late owner"
    );
    let live_row = inflight::load_inflight_state_read_only_result(&provider, CHANNEL)
        .unwrap()
        .unwrap();
    assert_eq!(live_row.current_msg_id, LATE_INFLIGHT);
    let calls = discord.calls_for(CHANNEL);
    let attempted: Vec<_> = calls
        .iter()
        .filter_map(|call| call.strip_prefix("DELETE "))
        .map(|path| path.rsplit('/').next().unwrap().parse::<u64>().unwrap())
        .collect();
    assert_eq!(
        attempted,
        [UNOWNED],
        "only definitive absence permits DELETE"
    );
    assert_eq!(deleted, 1);
    drop(root);
}

// An O channel keeps queue cards, response anchors and bound notices from orphan reclaim; a
// released channel keeps the earlier policy, with or without an inflight row naming its kind.
#[tokio::test]
async fn orphan_reclaim_keeps_o_owned_cards_anchors_and_notices_only_on_o_channels() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::services::discord::{busy_followup_retry_store, inflight, runtime_store as rs};
    use crate::services::tui_o::cutover::test_override;
    use crate::services::tui_prompt_dedupe::{
        TuiPromptAnchor, clear_prompt_anchor_for_response, record_prompt_anchor,
    };
    const CH: u64 = 848_301;
    let [card, anchor, notice, unowned] = [848_311, 848_312, 848_313, 848_314];
    let provider = ProviderKind::Claude;
    for (released, row) in [(false, false), (true, false), (true, true)] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _boot = match released {
            false => test_override::force_channels(&[(CH, ClaudeTui)]),
            true => test_override::force_candidates(&[(CH, ClaudeTui)]),
        };
        if released {
            test_override::with_channels(|boot| {
                boot.unwrap().candidate(CH).unwrap().release_for_test(CH)
            });
        }
        let shared = crate::services::discord::make_shared_data_for_tests();
        let cards =
            serde_json::json!([{"user_message_id": 848_398, "placeholder_message_id": card}]);
        let cards_path = rs::discord_queued_placeholders_root().unwrap();
        let cards_path = cards_path.join(format!("claude/{}/{CH}.json", shared.token_hash));
        std::fs::create_dir_all(cards_path.parent().unwrap()).unwrap();
        std::fs::write(cards_path, cards.to_string()).unwrap();
        record_prompt_anchor("claude", "reclaim-anchor", CH, anchor);
        busy_followup_retry_store::bind_notice_if_absent(&provider, CH, 848_399, notice).unwrap();
        if row {
            let mut state = inflight::InflightTurnState::new(
                provider.clone(),
                CH,
                None,
                0,
                848_397,
                848_396,
                String::new(),
                None,
                None,
                None,
                None,
                0,
            );
            state.runtime_kind = Some(ClaudeTui);
            let path =
                inflight::inflight_state_path(&rs::discord_inflight_root().unwrap(), &provider, CH);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
        }
        let spinner = super::super::formatting::build_processing_status_block("⠋");
        let page: Vec<_> = [
            (card, "..."),
            (anchor, "..."),
            (notice, spinner.as_str()),
            (unowned, "..."),
        ]
        .map(|(id, text)| message_json(id, CH, 7, text, "2020-01-01T00:00:00Z"))
        .into();
        let page = serde_json::Value::Array(page);
        let discord = MockDiscord::start_with(Arc::new(move |method, path| {
            (method == axum::http::Method::GET && path.ends_with("/messages"))
                .then(|| (200, page.clone()))
        }))
        .await;
        reclaim_orphan_placeholders(
            &discord.http,
            &shared,
            &provider,
            CH,
            7,
            1_700_000_000,
            &HashSet::new(),
        )
        .await;
        let slot = TuiPromptAnchor {
            channel_id: CH,
            message_id: anchor,
        };
        clear_prompt_anchor_for_response("claude", "reclaim-anchor", slot);
        let calls = discord.calls_for(CH);
        let deleted: Vec<u64> = calls
            .iter()
            .filter_map(|c| c.strip_prefix("DELETE ")?.rsplit('/').next()?.parse().ok())
            .collect();
        let expected = if released {
            vec![card, anchor, notice, unowned]
        } else {
            vec![unowned]
        };
        assert_eq!(deleted, expected, "released={released} row={row}");
    }
}

#[tokio::test]
async fn frozen_boot_panels_lose_only_chrome_and_never_post_a_restart_notice() {
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use axum::http::Method;

    const CH: u64 = 848_401;
    const BOT: u64 = 7;
    let [body, bare, linked, foreign] = [848_411, 848_412, 848_413, 848_414];
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let footer = "⠧ 진행 중 — claude (<t:1600000000:R>)";
    let preserved = format!("already-relayed response\n\n{footer}");
    let old = "2020-01-01T00:00:00Z";
    let page = serde_json::json!([
        message_json(body, CH, BOT, &preserved, old),
        message_json(bare, CH, BOT, footer, old),
        message_json(linked, CH, BOT, footer, old),
        message_json(foreign, CH, BOT + 1, footer, old),
    ]);
    let discord = MockDiscord::start_with(Arc::new(move |method, path| {
        if method == Method::GET && path.ends_with("/messages") {
            Some((200, page.clone()))
        } else if method == Method::PATCH {
            Some((
                200,
                message_json(body, CH, BOT, "already-relayed response", old),
            ))
        } else {
            None
        }
    }))
    .await;
    let plan = ReclaimScanPlan {
        protected_message_ids: HashSet::from([linked]),
        ..Default::default()
    };
    let finalized = reclaim_frozen_panels(
        &discord.http,
        &shared,
        &provider,
        CH,
        BOT,
        1_700_000_000,
        &plan,
    )
    .await;
    assert_eq!(finalized, 2);
    let writes: Vec<_> = discord
        .requests_for(CH)
        .into_iter()
        .filter(|request| !request.starts_with("GET "))
        .collect();
    assert_eq!(writes.len(), 2, "{writes:?}");
    let (edit, delete) = (&writes[0], &writes[1]);
    let payload = edit.splitn(3, ' ').nth(2).unwrap();
    assert!(edit.starts_with("PATCH ") && edit.contains(&format!("/messages/{body} ")));
    let payload: serde_json::Value = serde_json::from_str(payload).unwrap();
    assert_eq!(payload["content"], "already-relayed response");
    assert!(delete.starts_with("DELETE ") && delete.contains(&format!("/messages/{bare} ")));
}
