//! Main baselines, losses included: what the delivery frontier does when a dropped terminal
//! body sits under a later commit. A message saying "loss" marks a value the fix should flip.

use super::*;
use crate::services::session_host;

struct StrandedFrontierFixture {
    _root_guard: crate::config::TestEnvVarGuard,
    _root: tempfile::TempDir,
    shared: Arc<SharedData>,
    channel: serenity::ChannelId,
    tmux: &'static str,
}

impl StrandedFrontierFixture {
    fn new(channel: u64, tmux: &'static str, generation_unix_secs: i64) -> Self {
        let root = tempfile::TempDir::new().expect("isolated runtime root");
        let root_guard = crate::config::set_agentdesk_root_for_test(root.path());
        let shared = crate::services::discord::make_shared_data_for_tests();
        let generation_path = session_host::session_temp_path(tmux, "generation");
        std::fs::create_dir_all(std::path::Path::new(&generation_path).parent().unwrap()).unwrap();
        std::fs::write(&generation_path, "i6292").unwrap();
        filetime::set_file_mtime(
            &generation_path,
            filetime::FileTime::from_unix_time(generation_unix_secs, 0),
        )
        .unwrap();
        Self {
            _root_guard: root_guard,
            _root: root,
            shared,
            channel: serenity::ChannelId::new(channel),
            tmux,
        }
    }

    /// A confirmed watcher-direct delivery of `range` through the production funnel.
    fn commit(&self, range: (u64, u64), body: &str) {
        let identity = super::super::terminal_long_chunks::watcher_delivery_identity(
            dr::current_generation_mtime_ns(self.tmux),
            self.shared
                .relay_frontier_token(self.channel)
                .reset_incarnation,
            None,
        );
        let result = super::super::terminal_long_chunks::record_watcher_terminal_delivery(
            crate::services::discord::tmux::WatcherDeliveryTarget {
                shared: &self.shared,
                provider: &ProviderKind::Claude,
                channel_id: self.channel,
                tmux_session_name: self.tmux,
            },
            identity,
            range,
            Some(range.1),
            body,
        );
        assert_eq!(
            result,
            super::super::terminal_long_chunks::GuardedWatcherDeliveryResult::Persisted,
            "fixture commit {range:?} must reach the durable record"
        );
    }

    /// The orphan-frame seam dropping `[start, end)` with a non-empty body.
    fn drop_terminal(&self, start: u64, end: u64, committed_floor: u64, body: &'static str) {
        let facts = OrphanTerminalFrameFacts {
            current_response: body,
            response_sent_offset: 0,
            full_response_len: body.len(),
            data_start_offset: start,
            current_offset: end,
            terminal_event_consumed_offset: end,
            watcher_resend_committed: committed_floor,
            tmux_session_name: self.tmux,
            ..orphan_facts()
        };
        assert!(
            facts.record_required(),
            "the drop must be the I17 loss shape"
        );
        let _ = observe_orphan_terminal_frame(
            &self.shared,
            self.channel,
            &ProviderKind::Claude,
            &facts,
        );
    }

    fn durable_end(&self) -> Option<u64> {
        dr::resolved_delivered_frontier_end_current_generation(
            &ProviderKind::Claude,
            self.channel,
            self.tmux,
            Some(u64::MAX / 2),
        )
    }

    fn in_memory_end(&self) -> u64 {
        self.shared
            .tmux_relay_coord(self.channel)
            .confirmed_end_offset
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Durable and in-memory frontier END, pinned together.
    fn assert_frontier(&self, end: u64, context: &str) {
        assert_eq!(self.durable_end(), Some(end), "durable frontier {context}");
        assert_eq!(self.in_memory_end(), end, "in-memory frontier {context}");
    }
}

/// the next turn's commit carries the frontier over the dropped T31,
/// and a later replay of T31 cannot move it back.
#[test]
fn a_dropped_turn_under_the_next_turn_commit_baseline_6292() {
    let fx =
        StrandedFrontierFixture::new(6_292_031, "AgentDesk-claude-i6292-next-turn", 1_790_406_292);
    let (f, t31_end, t32_end) = (44_941_631, 45_008_615, 45_040_962);
    fx.commit((44_700_261, f), "T30 body");
    fx.drop_terminal(f, t31_end, f, "T31 report the watcher dropped (1204 bytes)");
    fx.commit((t31_end, t32_end), "T32 body");
    fx.assert_frontier(t32_end, "is T32's END: loss, T31 [f, t31_end) absorbed");
    assert!(
        !super::rowless_delivery_authority::ledger_owes_output(t31_end, fx.durable_end()),
        "loss: no rowless replay owes T31"
    );

    fx.commit((f, t31_end), "T31 report delivered by a replay");
    fx.assert_frontier(t32_end, "stays at the END max after the T31 replay");
}
