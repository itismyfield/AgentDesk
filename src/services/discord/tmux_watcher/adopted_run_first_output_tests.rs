use crate::services::discord::inflight::TurnSource;
use crate::services::discord::tmux::tmux_watcher::fixture_test_support::streaming_harness_tests::{
    CLAUDE, Harness, isolated_in_module, said, stop, user,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use poise::serenity_prelude as serenity;
use std::sync::{Arc, atomic::Ordering};

const T0: &str = "I7527 T0 delivered before the watcher started";
const T0_BODY: &str = "I7527 T0 answer the watcher relays itself";
const READ: &str = "I7527 T1 part the bridge reader got before its read failed";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_error_fallback_stamps_the_cursor_without_replacing_the_paused_watcher() {
    let test = "a_read_error_fallback_stamps_the_cursor_without_replacing_the_paused_watcher";
    if !isolated_in_module(module_path!(), test, &[]) {
        return;
    }
    for (case, mid_run) in [(91, false), (92, true)] {
        let seed = format!("{}{}{}", user("T0"), said(T0), stop());
        let mut h = Harness::on_shared(
            case,
            &seed,
            crate::services::discord::make_shared_data_for_tests(),
        )
        .await;
        let (_, gateway_url, _gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let ctx = discord_mock::serenity_context_over(h.http.clone(), gateway_url).await;
        assert!(h.shared.http.cached_serenity_ctx.set(ctx).is_ok());
        let f = seed.len() as u64;
        h.commit(0, f);
        let mut first = h.row_at(f);
        first.turn_source = TurnSource::Managed;
        first.user_msg_id = 7_527_000_000 + case;
        h.save(&first);
        let restored = crate::services::discord::tmux::restored_watcher_turn_from_inflight(
            &first, &h.tmux, true,
        );
        h.spawn_restoring(f, restored);
        h.append(format!("{}{}{}", user("T0b"), said(T0_BODY), stop()).as_bytes());
        h.drained("T0 terminal frame").await;
        assert!(
            h.showing(T0_BODY),
            "case {case}: the watcher delivered T0 itself"
        );
        assert!(
            h.row().is_none(),
            "case {case}: the watcher ended T0 itself"
        );
        let incumbent = h.watcher_cancel_token();

        let handle = h.shared.tmux_watchers.get(&h.channel).unwrap();
        handle.pause_epoch.fetch_add(1, Ordering::Relaxed);
        handle.paused.store(true, Ordering::Relaxed);
        drop(handle);
        let start = h.transcript_len();
        let mut next = h.row_at(start);
        next.turn_source = TurnSource::Managed;
        next.user_msg_id = 7_527_000_100 + case;
        h.save(&next);
        let token = crate::services::provider::CancelToken::from_persisted_turn_nonce(
            next.turn_nonce.clone(),
        );
        let token = Arc::new(token);
        token.bind_claude_tmux_session(&h.tmux);
        let author = serenity::UserId::new(7);
        let user_msg = serenity::MessageId::new(next.user_msg_id);
        let begin = crate::services::discord::mailbox_try_start_turn;
        assert!(begin(&h.shared, h.channel, token, author, user_msg).await);
        if mid_run {
            h.append(format!("{}{}", user("T1"), said(READ)).as_bytes());
        }
        let failed_at = h.transcript_len();
        let root = std::env::var("AGENTDESK_ROOT_DIR").unwrap();
        let fifo = format!("{root}/input-{case}");
        std::fs::write(&fifo, "").unwrap();
        let paths = (h.tmux.as_str(), h.path.as_str(), fifo.as_str());
        let offsets = (start, failed_at);
        let owner = next.effective_relay_owner_kind();
        crate::services::discord::turn_bridge::stamp_failed_followup_read_for_test(
            &h.shared, &CLAUDE, &mut next, paths, offsets, &incumbent,
        )
        .await;
        let row = h.row().expect("T1 keeps its row");
        assert_eq!(row.turn_nonce, next.turn_nonce);
        assert_eq!(row.effective_relay_owner_kind(), owner);
        assert_eq!(row.last_offset, failed_at);
        assert_eq!(row.input_fifo_path.as_deref(), Some(fifo.as_str()));
        assert!(
            h.shared
                .mailbox(h.channel)
                .snapshot()
                .await
                .cancel_token
                .is_some()
        );
        h.cancel();
        h.exited("T0 watcher teardown").await;
    }
}
