//! A pending-start worker completes its real claim: the claimed row is written and the
//! durable record is consumed.
use super::*;
use crate::services::discord::{inflight, tui_direct_pending_start};
use crate::test_support::wait::{WAIT_CAP, poll_within};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_start_worker_writes_its_claimed_row_and_consumes_the_record() {
    let root = tempfile::tempdir().expect("isolated runtime root");
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = super::super::super::make_shared_data_for_tests();
    let channel = ChannelId::new(6_325_960);
    let tmux = "c2b-pending-start-claim";
    let transcript = root.path().join("pending-start.jsonl");
    std::fs::write(&transcript, b"").expect("empty transcript");
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        tmux,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: transcript.to_str().expect("utf8 path").to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    synthetic_start::tests::install_covering_watcher(
        &shared,
        channel,
        tmux,
        transcript.to_str().unwrap(),
    );
    let anchor = 6_325_961u64;
    let record = tui_direct_pending_start::TuiDirectPendingStart {
        hosted_source: None,
        hosted_source_checked: false,
        provider: "claude".to_string(),
        channel_id: channel.get(),
        tmux_session_name: tmux.to_string(),
        prompt_text: "prompt".to_string(),
        anchor_message_id: anchor,
        lease_relay_owner: "bridge_adapter".to_string(),
        lease_runtime_kind: Some("claude_tui".to_string()),
        lease_turn_id: Some("turn-c2b-pending-start".to_string()),
        lease_session_key: None,
        generation: 0,
        created_at_ms: 0,
        observed_at_ms: 0,
        state: tui_direct_pending_start::PendingStartState::Waiting,
        attempt_count: 0,
        captured_source: None,
        native_turn_id: None,
    };
    tui_direct_pending_start::persist(&record).expect("persist record");

    let transition = shared
        .session_transition_locks
        .lock(channel)
        .try_lock_owned()
        .unwrap();
    tui_direct_pending_start::spawn_worker(
        shared.clone(),
        record,
        synthetic_start::pending_start_view_fn(),
        synthetic_start::pending_start_claim_fn(),
        synthetic_start::pending_start_abort_cleanup_fn(),
        synthetic_orphan_reclaim::pending_start_reclaim_orphan_fn(),
    );
    poll_within(
        async || {
            tui_direct_pending_start::records_for_channel("claude", channel.get())
                .iter()
                .any(|r| r.anchor_message_id == anchor && r.attempt_count > 0)
                .then_some(())
                .ok_or_else(|| "claim did not retry".to_owned())
        },
        WAIT_CAP,
        "contended claim retains its record",
    )
    .await
    .unwrap();
    drop(transition);
    poll_within(
        async || {
            (!tui_direct_pending_start::pending_synthetic_start_present("claude", channel.get()))
                .then_some(())
                .ok_or_else(|| "claim still pending".to_owned())
        },
        WAIT_CAP,
        "claim after transition release",
    )
    .await
    .unwrap();

    let row = inflight::load_inflight_state(&ProviderKind::Claude, channel.get())
        .expect("the claim wrote its row");
    assert_eq!(row.tmux_session_name.as_deref(), Some(tmux));
    assert!(
        !tui_direct_pending_start::pending_synthetic_start_present("claude", channel.get()),
        "the claimed record is consumed"
    );
}

#[tokio::test(start_paused = true)]
async fn pending_start_without_consumer_releases_records_and_anchors_before_retry() {
    use crate::services::discord::{tui_direct_pending_start as pending, turn_view_reconciler};
    use crate::services::tui_prompt_dedupe as dedupe;
    use crate::test_support::wait::await_within;

    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared
        .turn_view_reconciler
        .record_test_reactions(Arc::new(serenity::Http::new("fixture")));
    let channel = ChannelId::new(940_000_000_006_325_970);
    let anchors = [940_000_000_006_325_971, 940_000_000_006_325_972];
    for (id, captured_source) in [
        (anchors[0], None),
        (anchors[1], Some(("original.jsonl".to_owned(), 42))),
    ] {
        let tmux = format!("missing-watcher-{id}");
        let anchor = MessageId::new(id);
        let record = pending::TuiDirectPendingStart {
            provider: "claude".into(),
            channel_id: channel.get(),
            tmux_session_name: tmux.clone(),
            prompt_text: "pending".into(),
            anchor_message_id: id,
            lease_relay_owner: "bridge_adapter".into(),
            lease_turn_id: Some(format!("turn-{id}")),
            generation: 51,
            captured_source,
            ..Default::default()
        };
        assert!(
            turn_view_reconciler::note_tui_anchor_started(
                &shared,
                channel,
                anchor,
                72,
                "pending_start"
            )
            .await
        );
        dedupe::record_prompt_anchor("claude", &tmux, channel.get(), id);
        pending::persist(&record).unwrap();
    }
    pending::mark_present_on_restore(&shared, "claude");
    synthetic_start::restore_pending_starts(&shared);
    await_within(
        async {
            while pending::pending_synthetic_start_present("claude", channel.get())
                || shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .filter(|op| !op.add && op.emoji == '⏳')
                    .count()
                    < 2
            {
                tokio::time::sleep(pending::PENDING_START_POLL).await;
            }
        },
        pending::PENDING_START_CLAIM_RETRY_BACKOFF,
    )
    .await;
    assert!(pending::records_for_channel("claude", channel.get()).is_empty());
    assert!(
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).is_none()
    );
    for id in anchors {
        assert!(
            dedupe::prompt_anchor_for_response(
                "claude",
                &format!("missing-watcher-{id}"),
                channel.get()
            )
            .is_none()
        );
        let hourglass: Vec<_> = shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target.message_id.get() == id && op.emoji == '⏳')
            .map(|op| op.add)
            .collect();
        assert_eq!(hourglass, [true, false]);
    }
}
