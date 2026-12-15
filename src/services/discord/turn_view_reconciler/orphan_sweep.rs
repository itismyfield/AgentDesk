//! #4278 defense-in-depth: sweep ORPHANED `⏳` TUI-direct bot-anchor reactions.
//!
//! ## Why this exists
//! The normal `⏳ → ✅` completion ([`note_tui_anchor_completed`]) and the
//! #3296 aborted-anchor marker + TTL sweep both reconcile a synthetic turn's
//! `⏳`. But a `/loop` system-injection anchor whose synthetic turn-start
//! ABORTed on a FOREIGN stale inflight keeps its `⏳` pinned to the FOREIGN
//! prior turn's commit: while a live inflight on the same tmux session defers
//! the marker sweep (`inflight_defers_sweep` name-match branch), the `⏳`
//! lingers up to the 1-hour hard cap, and if the foreign phantom never commits
//! it only converges to `⚠`. Any path that left a `⏳` WITHOUT a live turn and
//! WITHOUT a covering marker (a lost in-memory pending-removal across restart,
//! a marker write that never landed, a code path that dropped the marker but
//! not the reaction) orphans the hourglass entirely — the channel fills with
//! "stuck work" cards (#4278, #3164 lineage).
//!
//! This sweep is the universal backstop: it reads the reconciler's OWN durable
//! per-target state (the `⏳` this bot added, with its `token_hash` identity —
//! #4049) and removes a `⏳` whose (provider, channel) has NO live inflight row
//! and NO abort marker covering the exact anchor, once the record has aged past
//! a conservative grace window. It never fights the live lifecycle: an active
//! turn (inflight row present) or a valid marker always defers to the primary
//! reconcilers, and the removal uses the SAME persisted bot identity that added
//! the `⏳` (add≡remove, #3164).

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use crate::services::provider::ProviderKind;

use super::*;

mod intake;

pub(super) const INTAKE_RETENTION_SOURCE: &str = "intake_view_retention";

/// #4278: grace window before the orphan-`⏳` defense sweep may remove a
/// persisted TUI-direct bot-anchor hourglass. A record younger than this is
/// skipped so a legitimately slow-starting turn (whose inflight row has not
/// landed yet, or whose completion `⏳`-removal is in flight) is never swept.
/// Comfortably above `ABORT_MARKER_TTL` (600s) so the #3296 marker + drain get
/// first claim on every aborted anchor; the orphan sweep only fires when NO
/// live turn and NO marker remain.
const ORPHAN_TUI_ANCHOR_MIN_AGE_SECS: u64 = 900;

/// #4278 defense-in-depth production entry (called by `placeholder_sweeper`'s
/// periodic loop, AFTER the #3296 marker sweep): sweep orphaned `⏳` TUI-direct
/// bot-anchor reactions.
///
/// Reads the turn-view reconciler's OWN durable per-target state (the `⏳` this
/// bot added, with its `token_hash` identity) and removes a `⏳` only when the
/// (provider, channel) has NO live inflight row AND no abort marker covers the
/// exact anchor, once the record has aged past the grace window. This is the
/// universal backstop for a `⏳` that neither the normal `⏳ → ✅` completion nor
/// the #3296 marker + TTL sweep ever cleared (an aborted synthetic turn whose
/// FOREIGN-pinned marker deferred to the 1-hour hard cap, a lost in-memory
/// pending-removal across restart, a marker that never landed). Conservative by
/// construction — an active turn or a valid marker always defers to the primary
/// reconcilers; removal uses the persisted `@me` that added the `⏳` (#3164).
pub async fn sweep_orphan_tui_anchor_reactions(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> usize {
    use crate::services::discord::{inflight, tui_direct_abort_marker, tui_direct_pending_start};
    // The pass cache can preserve a target early. Removal uses fresh checked reads.
    let marker_anchors: HashSet<(u64, u64)> = tui_direct_abort_marker::load_all()
        .into_iter()
        .filter(|marker| marker.provider.eq_ignore_ascii_case(provider.as_str()))
        .map(|marker| (marker.channel_id, marker.anchor_message_id))
        .collect();
    let has_live_inflight =
        |channel_id: u64| inflight::load_inflight_state_read_only(provider, channel_id).is_some();
    let has_valid_marker = |channel_id: u64, anchor_message_id: u64| {
        marker_anchors.contains(&(channel_id, anchor_message_id))
    };
    // Recheck ownership at removal time under the target lock.
    let holds_before_removal = |channel_id: u64, anchor_message_id: u64| {
        !matches!(
            tui_direct_pending_start::holds_for_retention(
                provider,
                channel_id,
                Some(anchor_message_id)
            ),
            Ok(false)
        ) || !matches!(
            tui_direct_abort_marker::holds_for_retention(provider, channel_id, anchor_message_id),
            Ok(false)
        ) || !matches!(
            inflight::load_inflight_state_read_only_result(provider, channel_id),
            Ok(None)
        )
    };
    let now = SystemTime::now();
    let cleared = sweep_orphan_tui_anchors_with_probes(
        &shared.turn_view_reconciler,
        shared,
        now,
        Duration::from_secs(ORPHAN_TUI_ANCHOR_MIN_AGE_SECS),
        &has_live_inflight,
        &has_valid_marker,
        &holds_before_removal,
        "orphan_tui_anchor_sweep",
    )
    .await;
    cleared + intake::sweep(&shared.turn_view_reconciler, shared, now).await
}

/// A persisted `tui_direct_bot_anchor` target currently in the `⏳` (Pending)
/// state that MAY be an orphan. The caller (`placeholder_sweeper`) supplies the
/// live-inflight / valid-marker signals the orphan verdict needs.
pub(in crate::services::discord) struct PendingAnchorCandidate {
    pub channel_id: u64,
    pub message_id: u64,
    /// Age since the persisted `⏳` record was last written (file mtime proxy).
    /// Records younger than the grace window are skipped so a legitimately
    /// slow-starting turn (whose inflight row has not landed yet) is never
    /// swept.
    pub attached_age: Duration,
}

/// Pure orphan verdict (conservative by design, #4278): a `⏳` is only swept
/// when it has aged past the grace window AND there is no live inflight row for
/// the channel AND no abort marker covers the exact anchor. Any single hold
/// (young record / live turn / valid marker) defers to the primary reconcilers.
pub(in crate::services::discord) fn orphan_tui_anchor_should_clear(
    attached_age: Duration,
    min_age: Duration,
    has_live_inflight: bool,
    has_valid_marker: bool,
) -> bool {
    attached_age >= min_age && !has_live_inflight && !has_valid_marker
}

/// Drive one orphan-`⏳` sweep pass over the reconciler's persisted
/// `tui_direct_bot_anchor` targets. Generic over the live-inflight and
/// valid-marker probes so the production sweep supplies the real inflight /
/// abort-marker store reads while a test drives the verdict directly. Returns
/// the number of orphan `⏳` reactions resolved this pass.
///
/// `has_live_inflight` / `has_valid_marker` feed the CHEAP pass-level verdict
/// (the caller may serve them from a pass-local cache); `holds_before_removal`
/// is the codex-r1 TOCTOU closer — re-evaluated FRESH inside the removal's
/// `target_lock` (see [`TurnViewReconciler::clear_orphan_pending_tui_anchor`]),
/// so a deferred claim / recovery that saved an inflight row, a marker, or a
/// durable pending-start AFTER the verdict aborts the removal instead of
/// stripping a legitimate `⏳`.
#[allow(clippy::too_many_arguments)]
pub(in crate::services::discord) async fn sweep_orphan_tui_anchors_with_probes(
    reconciler: &TurnViewReconciler,
    shared: &SharedData,
    now: SystemTime,
    min_age: Duration,
    has_live_inflight: &(dyn Fn(u64) -> bool + Send + Sync),
    has_valid_marker: &(dyn Fn(u64, u64) -> bool + Send + Sync),
    holds_before_removal: &(dyn Fn(u64, u64) -> bool + Send + Sync),
    source: &'static str,
) -> usize {
    let mut cleared = 0usize;
    for candidate in reconciler.persisted_pending_tui_anchors(shared, now) {
        if !orphan_tui_anchor_should_clear(
            candidate.attached_age,
            min_age,
            has_live_inflight(candidate.channel_id),
            has_valid_marker(candidate.channel_id, candidate.message_id),
        ) {
            continue;
        }
        if reconciler
            .clear_orphan_pending_tui_anchor(
                shared,
                ChannelId::new(candidate.channel_id),
                MessageId::new(candidate.message_id),
                holds_before_removal,
                source,
            )
            .await
        {
            cleared += 1;
            tracing::warn!(
                channel_id = candidate.channel_id,
                anchor_message_id = candidate.message_id,
                attached_age_secs = candidate.attached_age.as_secs(),
                source,
                "tui_direct: swept orphan ⏳ anchor (no live turn, no reconcile marker) (#4278)"
            );
        }
    }
    cleared
}

fn is_pending_tui_anchor(record: &PersistedTargetState, provider: &str) -> bool {
    record.version == PERSISTED_STATE_VERSION
        && record.provider == provider
        && TurnViewTargetKind::from_str(&record.kind)
            == Some(TurnViewTargetKind::TuiDirectBotAnchor)
        && TurnViewState::from_str(&record.applied) == Some(TurnViewState::Pending)
}

impl TurnViewReconciler {
    /// Enumerate persisted `tui_direct_bot_anchor` targets currently in the
    /// `⏳` (Pending) state that belong to THIS runtime's provider. Read-only:
    /// never mutates or deletes on-disk state (a malformed / mismatched file is
    /// simply skipped, left for [`load_persisted_target`]'s own repair path).
    pub(in crate::services::discord) fn persisted_pending_tui_anchors(
        &self,
        shared: &SharedData,
        now: SystemTime,
    ) -> Vec<PendingAnchorCandidate> {
        let Some(root) =
            crate::services::discord::runtime_store::discord_turn_view_reconciler_root()
        else {
            return Vec::new();
        };
        let dir = root.join(TurnViewTargetKind::TuiDirectBotAnchor.as_str());
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(record) = serde_json::from_str::<PersistedTargetState>(&text) else {
                continue;
            };
            if !is_pending_tui_anchor(&record, shared.provider.as_str()) {
                continue;
            }
            let attached_age = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|mtime| now.duration_since(mtime).ok())
                .unwrap_or(Duration::ZERO);
            candidates.push(PendingAnchorCandidate {
                channel_id: record.channel_id,
                message_id: record.message_id,
                attached_age,
            });
        }
        candidates
    }

    /// Remove an orphaned `⏳` from a pending `tui_direct_bot_anchor`, then
    /// delete the persisted target. The removal resolves the PERSISTED bot
    /// identity (`token_hash`, #4049) so the same `@me` that added the `⏳`
    /// removes it (add≡remove, #3164). Fail-open: a transient delivery failure
    /// keeps the record for the next pass; a permanently-gone message
    /// terminates the record. Returns `true` iff this call resolved the orphan.
    ///
    /// TOCTOU guard (codex r1): the pass-level orphan verdict and this removal
    /// are not atomic — a deferred synthetic claim / recovery can save an
    /// inflight row, an abort marker, or a durable pending-start in between.
    /// `holds_before_removal(channel_id, anchor_message_id)` is therefore
    /// re-evaluated FRESH here, inside the `target_lock`, immediately before
    /// the reaction removal; any hold that appeared aborts the sweep for this
    /// pass (record preserved, `⏳` untouched).
    pub(in crate::services::discord) async fn clear_orphan_pending_tui_anchor(
        &self,
        shared: &SharedData,
        channel_id: ChannelId,
        message_id: MessageId,
        holds_before_removal: &(dyn Fn(u64, u64) -> bool + Send + Sync),
        source: &'static str,
    ) -> bool {
        let target = TurnViewTarget::tui_direct_bot_anchor(channel_id, message_id);
        let target_lock = self.target_lock(target);
        let _guard = target_lock.lock().await;
        let current = self
            .targets
            .get(&target)
            .map(|entry| entry.clone())
            .or_else(|| self.load_persisted_target(target, shared, source));
        let Some(current) = current else {
            // A concurrent drain / marker sweep / normal completion already
            // resolved this anchor between enumeration and now — nothing to do.
            return false;
        };
        if current.applied != TurnViewState::Pending {
            // A terminal / queue-marker state is owned by the live lifecycle;
            // the orphan sweep only ever removes a stranded `⏳`.
            self.targets.insert(target, current);
            return false;
        }
        if holds_before_removal(channel_id.get(), message_id.get()) {
            // codex r1 TOCTOU: a hold (live inflight / marker / pending-start)
            // landed between the verdict and this locked removal — the `⏳` is
            // legitimate again; defer to the primary reconcilers.
            tracing::debug!(
                channel_id = channel_id.get(),
                anchor_message_id = message_id.get(),
                source,
                "orphan ⏳ sweep aborted: a hold appeared before removal (#4278 codex r1)"
            );
            self.targets.insert(target, current);
            return false;
        }
        let delivery = self
            .apply_diff(
                shared,
                target,
                TurnViewState::Pending,
                TurnViewState::None,
                &current.identity,
                source,
            )
            .await;
        match delivery {
            TurnViewDelivery::Delivered | TurnViewDelivery::FailedPermanent => {
                self.discard_target_locked(target, source, &target_lock);
                true
            }
            TurnViewDelivery::Failed => {
                // Transient (5xx / rate-limit / transport): keep the record so
                // the next sweep pass retries the removal.
                self.targets.insert(target, current);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Isolate each test from the process-global `AGENTDESK_ROOT_DIR` (mirrors
    /// the reconciler `tests.rs` `ScopedRuntimeRoot`): acquire the crate env
    /// lock for the full scope, point the env at a private temp dir, restore on
    /// drop. The guard is held across `.await` points; sound because these run
    /// on the current-thread `#[tokio::test]` runtime (the future never moves
    /// threads).
    struct ScopedRuntimeRoot {
        _lock: std::sync::MutexGuard<'static, ()>,
        _temp: tempfile::TempDir,
        prev: Option<std::ffi::OsString>,
    }

    impl Drop for ScopedRuntimeRoot {
        fn drop(&mut self) {
            unsafe {
                match self.prev.take() {
                    Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                    None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
                }
            }
        }
    }

    #[must_use]
    fn scoped_runtime_root() -> ScopedRuntimeRoot {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
        let temp = tempfile::tempdir().expect("create temp runtime dir for orphan-sweep test");
        unsafe {
            std::env::set_var(
                "AGENTDESK_ROOT_DIR",
                temp.path().to_str().expect("temp path must be valid utf-8"),
            );
        }
        ScopedRuntimeRoot {
            _lock: lock,
            _temp: temp,
            prev,
        }
    }

    fn anchor_target(channel_id: u64, message_id: u64) -> TurnViewTarget {
        TurnViewTarget::tui_direct_bot_anchor(
            ChannelId::new(channel_id),
            MessageId::new(message_id),
        )
    }

    fn write_pending_anchor(shared: &SharedData, channel_id: u64, message_id: u64) {
        let target = anchor_target(channel_id, message_id);
        write_pending_target(shared, target);
    }

    fn write_pending_target(shared: &SharedData, target: TurnViewTarget) -> PathBuf {
        let record = PersistedTargetState {
            version: PERSISTED_STATE_VERSION,
            provider: shared.provider.as_str().to_string(),
            kind: target.kind.as_str().to_string(),
            channel_id: target.channel_id.get(),
            message_id: target.message_id.get(),
            owner_generation: 7,
            owner_turn_id: "turn-orphan".to_string(),
            applied: TurnViewState::Pending.as_str().to_string(),
            identity_label: target.kind.identity_label().to_string(),
            token_hash: Some(shared.token_hash.clone()),
            start_attempt_id: None,
            accept_attempt_id: None,
            classifier_abort_attempt_id: None,
        };
        let path = TurnViewReconciler::persisted_target_path(target).expect("persisted path");
        let json = serde_json::to_string_pretty(&record).expect("serialize persisted anchor");
        crate::services::discord::runtime_store::atomic_write(&path, &json)
            .expect("write persisted anchor");
        path
    }

    fn persisted_exists(channel_id: u64, message_id: u64) -> bool {
        TurnViewReconciler::persisted_target_path(anchor_target(channel_id, message_id))
            .expect("persisted path")
            .exists()
    }

    fn hourglass_removed(reconciler: &TurnViewReconciler, message_id: u64) -> bool {
        reconciler
            .ops()
            .iter()
            .any(|op| op.target.message_id.get() == message_id && !op.add && op.emoji == '⏳')
    }

    // Pure verdict truth table: the `⏳` is swept ONLY when aged AND no live
    // turn AND no covering marker; any single hold defers to the reconcilers.
    #[test]
    fn orphan_verdict_requires_aged_and_no_live_turn_and_no_marker() {
        let min = Duration::from_secs(600);
        let aged = Duration::from_secs(900);
        let young = Duration::from_secs(60);

        assert!(orphan_tui_anchor_should_clear(aged, min, false, false));
        // young record → skip (a turn may still be starting).
        assert!(!orphan_tui_anchor_should_clear(young, min, false, false));
        // live inflight row → skip (active turn owns the ⏳).
        assert!(!orphan_tui_anchor_should_clear(aged, min, true, false));
        // valid abort marker → skip (marker + drain own the reconcile).
        assert!(!orphan_tui_anchor_should_clear(aged, min, false, true));
    }

    // Enumeration returns only THIS provider's pending anchors; a non-pending
    // (e.g. completed) persisted target and a different-provider record are
    // excluded.
    #[tokio::test]
    async fn enumerate_returns_only_matching_provider_pending_anchors() {
        let _root = scoped_runtime_root();
        let reconciler = TurnViewReconciler::default();
        let shared = crate::services::discord::make_shared_data_for_tests();

        write_pending_anchor(&shared, 5001, 6001);
        // A completed target must not be enumerated (only ⏳ is swept).
        let completed = anchor_target(5002, 6002);
        let completed_record = PersistedTargetState {
            version: PERSISTED_STATE_VERSION,
            provider: shared.provider.as_str().to_string(),
            kind: completed.kind.as_str().to_string(),
            channel_id: 5002,
            message_id: 6002,
            owner_generation: 7,
            owner_turn_id: "turn-done".to_string(),
            applied: TurnViewState::Completed.as_str().to_string(),
            identity_label: completed.kind.identity_label().to_string(),
            token_hash: Some(shared.token_hash.clone()),
            start_attempt_id: None,
            accept_attempt_id: None,
            classifier_abort_attempt_id: None,
        };
        let path = TurnViewReconciler::persisted_target_path(completed).expect("path");
        crate::services::discord::runtime_store::atomic_write(
            &path,
            &serde_json::to_string_pretty(&completed_record).unwrap(),
        )
        .unwrap();

        let candidates = reconciler.persisted_pending_tui_anchors(&shared, SystemTime::now());
        assert_eq!(candidates.len(), 1, "only the pending anchor is enumerated");
        assert_eq!(candidates[0].channel_id, 5001);
        assert_eq!(candidates[0].message_id, 6001);
    }

    // Full sweep: an aged orphan `⏳` with no live turn and no marker is
    // removed (⏳ reaction removed + persisted record deleted).
    #[tokio::test]
    async fn sweep_removes_aged_orphan_hourglass() {
        let _root = scoped_runtime_root();
        let reconciler = TurnViewReconciler::default();
        let shared = crate::services::discord::make_shared_data_for_tests();
        write_pending_anchor(&shared, 7001, 8001);

        let no_inflight = |_: u64| false;
        let no_marker = |_: u64, _: u64| false;
        let no_hold = |_: u64, _: u64| false;
        let cleared = sweep_orphan_tui_anchors_with_probes(
            &reconciler,
            &shared,
            // Force the record to read as aged: sweep "now" far in the future.
            SystemTime::now() + Duration::from_secs(3600),
            Duration::from_secs(600),
            &no_inflight,
            &no_marker,
            &no_hold,
            "test_orphan_sweep",
        )
        .await;

        assert_eq!(cleared, 1, "the orphan ⏳ is swept");
        assert!(hourglass_removed(&reconciler, 8001), "⏳ reaction removed");
        assert!(
            !persisted_exists(7001, 8001),
            "persisted orphan record deleted after removal"
        );
    }

    // Conservative skip: a live inflight row (active turn) OR a valid marker
    // defers the sweep — the `⏳` survives untouched.
    #[tokio::test]
    async fn sweep_skips_when_live_turn_or_marker_present() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();

        for (channel, message, live, marker) in
            [(7101_u64, 8101_u64, true, false), (7102, 8102, false, true)]
        {
            let reconciler = TurnViewReconciler::default();
            write_pending_anchor(&shared, channel, message);
            let inflight = move |_: u64| live;
            let has_marker = move |_: u64, _: u64| marker;
            let no_hold = |_: u64, _: u64| false;
            let cleared = sweep_orphan_tui_anchors_with_probes(
                &reconciler,
                &shared,
                SystemTime::now() + Duration::from_secs(3600),
                Duration::from_secs(600),
                &inflight,
                &has_marker,
                &no_hold,
                "test_orphan_sweep",
            )
            .await;
            assert_eq!(cleared, 0, "an active turn / valid marker defers the sweep");
            assert!(
                !hourglass_removed(&reconciler, message),
                "⏳ must not be removed while held"
            );
            assert!(
                persisted_exists(channel, message),
                "persisted record survives a held sweep"
            );
        }
    }

    // Young record skip: a freshly-attached `⏳` (within the grace window) is
    // never swept even with no live turn and no marker.
    #[tokio::test]
    async fn sweep_skips_young_record_within_grace_window() {
        let _root = scoped_runtime_root();
        let reconciler = TurnViewReconciler::default();
        let shared = crate::services::discord::make_shared_data_for_tests();
        write_pending_anchor(&shared, 7201, 8201);

        let no_inflight = |_: u64| false;
        let no_marker = |_: u64, _: u64| false;
        let no_hold = |_: u64, _: u64| false;
        let cleared = sweep_orphan_tui_anchors_with_probes(
            &reconciler,
            &shared,
            SystemTime::now(), // record just written → age ~0 < grace
            Duration::from_secs(600),
            &no_inflight,
            &no_marker,
            &no_hold,
            "test_orphan_sweep",
        )
        .await;

        assert_eq!(cleared, 0, "a young ⏳ is within the grace window");
        assert!(persisted_exists(7201, 8201), "young record survives");
    }

    // codex r1 TOCTOU interleaving: the pass-level verdict sees NO holds (the
    // anchor looks orphaned), but a hold (e.g. a deferred claim saving its
    // abort marker / inflight row) lands BEFORE the locked removal runs. The
    // fresh `holds_before_removal` re-verification inside the target_lock must
    // abort the removal: no `⏳` reaction op, record preserved. RED if the
    // removal trusts the stale verdict.
    #[tokio::test]
    async fn sweep_aborts_when_hold_appears_between_verdict_and_removal() {
        let _root = scoped_runtime_root();
        let reconciler = TurnViewReconciler::default();
        let shared = crate::services::discord::make_shared_data_for_tests();
        write_pending_anchor(&shared, 7301, 8301);

        // Verdict-time probes: no live turn, no marker → candidate passes.
        let no_inflight = |_: u64| false;
        let no_marker = |_: u64, _: u64| false;
        // Removal-time fresh re-probe: the marker/inflight save has now landed.
        let hold_appeared = |channel_id: u64, anchor_message_id: u64| {
            assert_eq!(channel_id, 7301, "re-probe targets the candidate channel");
            assert_eq!(anchor_message_id, 8301, "re-probe targets the exact anchor");
            true
        };
        let cleared = sweep_orphan_tui_anchors_with_probes(
            &reconciler,
            &shared,
            SystemTime::now() + Duration::from_secs(3600),
            Duration::from_secs(600),
            &no_inflight,
            &no_marker,
            &hold_appeared,
            "test_orphan_sweep",
        )
        .await;

        assert_eq!(
            cleared, 0,
            "a hold appearing after the verdict must abort the removal"
        );
        assert!(
            !hourglass_removed(&reconciler, 8301),
            "the now-legitimate ⏳ must not be removed"
        );
        assert!(
            persisted_exists(7301, 8301),
            "the persisted record survives the aborted removal"
        );
    }

    fn aged_pending_anchor(shared: &SharedData, channel_id: u64, message_id: u64) {
        write_pending_anchor(shared, channel_id, message_id);
        let path = TurnViewReconciler::persisted_target_path(anchor_target(channel_id, message_id))
            .expect("persisted path");
        crate::services::discord::test_fixtures::age_file(&path, 1_000);
    }

    fn anchor_fingerprint(channel_id: u64, message_id: u64) -> Option<(Vec<u8>, SystemTime)> {
        let path = TurnViewReconciler::persisted_target_path(anchor_target(channel_id, message_id));
        crate::services::discord::test_fixtures::fingerprint(&path.unwrap())
    }

    #[tokio::test]
    async fn production_sweep_clears_aged_legacy_anchor() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        aged_pending_anchor(&shared, 6_325_408_002, 18_002);
        assert_eq!(
            sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await,
            1
        );
        assert!(hourglass_removed(&shared.turn_view_reconciler, 18_002));
    }

    #[tokio::test]
    async fn runtime_hygiene_intake_sweep_expires_orphans_and_keeps_live_targets() {
        let root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let stale = 8 * 24 * 60 * 60;
        let cases = [
            (51, "pending", stale, false),
            (52, "completed", stale, false),
            (53, "queued", stale, false),
            (54, "pending", stale, true),
            (55, "pending", 60 * 60, false),
        ];
        let mut paths = Vec::new();
        for (channel, applied, age, live) in cases {
            let message = channel + 100;
            let target = TurnViewTarget::intake_user_message(
                ChannelId::new(channel),
                MessageId::new(message),
            );
            let path = TurnViewReconciler::persisted_target_path(target).unwrap();
            let record = PersistedTargetState {
                version: PERSISTED_STATE_VERSION,
                provider: shared.provider.as_str().into(),
                kind: target.kind.as_str().into(),
                channel_id: channel,
                message_id: message,
                owner_generation: 7,
                owner_turn_id: "test-turn".into(),
                applied: applied.into(),
                identity_label: target.kind.identity_label().into(),
                token_hash: Some(shared.token_hash.clone()),
                start_attempt_id: None,
                accept_attempt_id: None,
                classifier_abort_attempt_id: None,
            };
            crate::services::discord::runtime_store::atomic_write(
                &path,
                &serde_json::to_string(&record).unwrap(),
            )
            .unwrap();
            crate::services::discord::test_fixtures::age_file(&path, age);
            paths.push(path);
            if live {
                let state = crate::services::discord::inflight::InflightTurnState::new(
                    shared.provider.clone(),
                    channel,
                    None,
                    42,
                    message,
                    message + 1,
                    "test prompt".into(),
                    None,
                    None,
                    None,
                    None,
                    0,
                );
                crate::services::discord::inflight::save_inflight_state(&state).unwrap();
            }
        }

        let queue = crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join(shared.provider.as_str())
            .join(&shared.token_hash)
            .join("52.json");
        fs::create_dir_all(queue.parent().unwrap()).unwrap();
        fs::write(
            &queue,
            serde_json::json!({
                "version": 2, "items": [], "head_injection": null,
                "retained_inputs": [], "terminal_identities": [],
            })
            .to_string(),
        )
        .unwrap();

        let cleared = sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await;
        assert!(paths[3].exists() && paths[4].exists());
        assert_eq!(cleared, 3);
        assert!(paths[..3].iter().all(|path| !path.exists()));
        assert!(queue.exists());
        assert!(hourglass_removed(&shared.turn_view_reconciler, 151));
        assert!(
            !shared
                .turn_view_reconciler
                .ops()
                .iter()
                .any(|op| op.target.message_id.get() == 152)
        );
        drop(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn intake_sweep_clears_only_unowned_messages_beside_a_v2_queue() {
        use crate::services::turn_orchestrator::v2_queue;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let mut paths = Vec::new();
        for (channel, live_owner) in [(61, true), (62, false)] {
            let channel = ChannelId::new(channel);
            let [orphan, primary, merged] = [101, 102, 103].map(|offset| channel.get() + offset);
            let persistence = crate::services::discord::queue_dispatch::persistence_context(
                &shared,
                &shared.provider,
                channel,
            );
            let (queue, namespace) = v2_queue(&persistence, channel).unwrap();
            fs::create_dir_all(queue.parent().unwrap()).unwrap();
            fs::write(
                &queue,
                serde_json::json!({
                    "version": 2, "namespace": namespace,
                    "items": [{"author_id": 7, "message_id": primary, "text": "queued input",
                               "queued_generation": 7, "source_message_ids": [primary, merged]}],
                    "head_injection": null, "retained_inputs": [], "terminal_identities": [],
                })
                .to_string(),
            )
            .unwrap();
            if live_owner {
                shared
                    .mailbox(channel)
                    .v2_ensure(queue, namespace)
                    .await
                    .unwrap();
            }
            for message in [orphan, primary, merged] {
                let target = TurnViewTarget::intake_user_message(channel, MessageId::new(message));
                let path = write_pending_target(&shared, target);
                crate::services::discord::test_fixtures::age_file(&path, 8 * 24 * 60 * 60);
                paths.push((path, target, message != orphan));
            }
        }

        let cleared = sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await;
        let remaining: Vec<_> = paths.iter().map(|(path, _, _)| path.exists()).collect();
        assert_eq!(remaining, [false, true, true, false, true, true]);
        assert_eq!(cleared, 2);
        for (_, target, owned) in paths {
            assert_eq!(
                shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .any(|op| { op.target == target && !op.add && op.emoji == '⏳' }),
                !owned,
                "{target:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn archive_expiry_moves_old_intake_held_by_native_input() {
        use crate::services::discord::test_fixtures::age_file;
        use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;

        let root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let history = root.path().join("runtime/injected_frames.json");
        let channel = 1_200_000_000_300_000_000;
        let [old, recent] = [channel, channel + 1].map(|channel| {
            let _fixture = Fixture::at(history.clone(), channel, true);
            let target = TurnViewTarget::intake_user_message(
                ChannelId::new(channel),
                MessageId::new(channel + 1),
            );
            write_pending_target(&shared, target)
        });
        age_file(&old, 8 * 24 * 60 * 60);
        let before = fs::read(&old).unwrap();
        let log = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let capture = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(log.reopen().unwrap())
                .finish(),
        );
        let swept = sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await;
        drop(capture);
        let logs = fs::read_to_string(log.path()).unwrap();
        assert_eq!(swept, 1, "{logs}");
        assert!(
            logs.lines().any(|line| {
                line.contains("expired runtime record archived")
                    && line.contains("native_input_owned")
                    && line.contains("path=")
                    && line.contains("age_seconds=")
            }),
            "{logs}"
        );
        assert!(!old.exists());
        assert!(recent.is_file());
        assert!(!hourglass_removed(
            &shared.turn_view_reconciler,
            channel + 1
        ));
        let archive = old
            .parent()
            .unwrap()
            .with_file_name("archive")
            .join("intake_user_message");
        let archived: Vec<_> = fs::read_dir(archive)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(archived.len(), 1);
        assert_eq!(
            fs::read(archived[0].path().join(old.file_name().unwrap())).unwrap(),
            before
        );
        assert_eq!(
            sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await,
            0
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn intake_sweep_cleans_other_views_when_a_native_transcript_is_missing() {
        use crate::services::discord::{inflight, test_fixtures::age_file};
        use crate::services::tui_input::human_frame::history::v2::{
            Registry,
            native::{Disposition, registrations_fingerprint},
            native_support::Fixture,
        };
        use crate::services::tui_o::writer::input_facts::native::Barrier;
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use serde_json::json;

        let root = crate::config::TestRuntimeRootGuard::new();
        let runtime = root.path().join("runtime");
        let history_path = runtime.join("injected_frames.json");
        let ns = "native-fixture";
        let first_channel = 1_200_000_000_100_000_000;
        let expired = Fixture::at(runtime.join("old-frames.json"), first_channel, true);
        let transcript = &expired.ticket.source.as_ref().unwrap().transcript;
        expired
            .history
            .note_native_any_key(ns, &expired.ticket)
            .unwrap();
        assert_eq!(
            expired.history.receipt(
                ns,
                &expired.ticket.key,
                (transcript, 0, "user", Some("own"), "한국어 원본 입력"),
            ),
            Some(true)
        );
        let registrations = expired
            .history
            .native_classification_registrations()
            .unwrap();
        let barrier: Barrier = serde_json::from_value(json!({
            "namespace": ns, "ticket": expired.ticket,
            "membership_range": [0, 1], "membership_row": "own",
            "foreign_range": [1, 2], "foreign_row": "interrupt",
            "foreign_hashes": ["interrupt"], "through": 2,
            "registrations_fingerprint": registrations_fingerprint(&registrations).unwrap(),
        }))
        .unwrap();
        assert!(expired.history.record_native_barrier(&barrier).unwrap());
        let cancelled = Fixture::outcome(Disposition::Cancelled);
        expired
            .history
            .record_native_outcome(ns, &expired.ticket, &cancelled)
            .unwrap();
        expired
            .history
            .ack_native_cleanup(ns, &expired.ticket, &cancelled)
            .unwrap();
        let archived = expired
            .history
            .native_boot_record(ns, &expired.ticket)
            .unwrap();
        Registry::at(history_path.clone())
            .adopt_native_records(std::slice::from_ref(&archived))
            .unwrap();
        await_within(
            inflight::persist_native_boot_record_off_worker(runtime.clone(), archived),
            WAIT_CAP,
        )
        .await
        .unwrap();

        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        let reconciler = &shared.turn_view_reconciler;
        let orphan_channel = first_channel + 3;
        let mut views = Vec::new();
        for channel in first_channel..=orphan_channel {
            let aged = channel == first_channel || channel == orphan_channel;
            if !aged {
                let healthy = Fixture::at(history_path.clone(), channel, true);
                let executed = Fixture::outcome(Disposition::Executed);
                healthy
                    .history
                    .record_native_outcome(ns, &healthy.ticket, &executed)
                    .unwrap();
                healthy
                    .history
                    .ack_native_cleanup(ns, &healthy.ticket, &executed)
                    .unwrap();
                healthy.history.project(&json!({
                    "namespace": ns, "terminal_identities": [{"identity": healthy.ticket.key["identity"]}],
                })).unwrap();
            }
            let (channel, message) = (ChannelId::new(channel), MessageId::new(channel + 1));
            let target = TurnViewTarget::intake_user_message(channel, message);
            assert!(
                await_within(
                    reconciler.note_turn_started(
                        &shared,
                        target,
                        TurnViewOwner::for_message(channel, message, 1),
                        TurnViewIdentity::IntakeShared,
                        "test_intake_sweep",
                    ),
                    WAIT_CAP,
                )
                .await
            );
            let path = TurnViewReconciler::persisted_target_path(target).unwrap();
            if aged {
                age_file(&path, 8 * 24 * 60 * 60);
            }
            views.push((message.get(), path));
        }
        fs::rename(transcript, root.path().join("expired-transcript.jsonl")).unwrap();
        let log = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let capture = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(log.reopen().unwrap())
                .finish(),
        );

        let cleared = await_within(
            sweep_orphan_tui_anchor_reactions(&shared, &shared.provider),
            WAIT_CAP,
        )
        .await;
        assert!(
            !views[3].1.exists(),
            "the next sweep must delete unrelated expired intake"
        );
        assert_eq!(cleared, 4);
        assert!(!views[0].1.exists());
        assert!(!hourglass_removed(reconciler, views[0].0));
        for (message, path) in &views[1..] {
            assert!(!path.exists());
            assert!(hourglass_removed(reconciler, *message));
        }
        assert_eq!(
            await_within(
                sweep_orphan_tui_anchor_reactions(&shared, &shared.provider),
                WAIT_CAP,
            )
            .await,
            0
        );
        drop(capture);
        let logs = fs::read_to_string(log.path()).unwrap();
        let audits: Vec<_> = logs
            .lines()
            .filter(|line| line.contains("expired runtime record archived"))
            .collect();
        assert_eq!(audits.len(), 1, "{logs}");
        assert!(
            audits[0].contains("native_custody_channel_refused"),
            "{logs}"
        );
    }

    /// A not-sent copy of a first input settled in the same generation never
    /// finishes cleanup, so it must not hold the settled residue forever.
    #[cfg(unix)]
    #[tokio::test]
    async fn intake_sweep_clears_settled_residue_beside_a_not_sent_copy() {
        use crate::services::tui_input::human_frame::history::v2::{
            native::Disposition, native_support::Fixture,
        };
        use serde_json::json;

        let root = crate::config::TestRuntimeRootGuard::new();
        let history_path = root.path().join("runtime").join("injected_frames.json");
        let ns = "native-fixture";
        let channel = 1_200_000_000_200_000_000;
        let settled = Fixture::at(history_path.clone(), channel, true);
        let executed = Fixture::outcome(Disposition::Executed);
        settled
            .history
            .record_native_outcome(ns, &settled.ticket, &executed)
            .unwrap();
        settled
            .history
            .ack_native_cleanup(ns, &settled.ticket, &executed)
            .unwrap();
        settled.history.project(&json!({
            "namespace": ns, "terminal_identities": [{"identity": settled.ticket.key["identity"]}],
        })).unwrap();
        let copy = Fixture::at_execution(history_path, channel, true, "incarnation-2");
        copy.history
            .native_not_sent_blocking(ns, &copy.ticket)
            .unwrap();

        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        let (channel, message) = (ChannelId::new(channel), MessageId::new(channel + 1));
        let target = TurnViewTarget::intake_user_message(channel, message);
        assert!(
            shared
                .turn_view_reconciler
                .note_turn_started(
                    &shared,
                    target,
                    TurnViewOwner::for_message(channel, message, 1),
                    TurnViewIdentity::IntakeShared,
                    "test_intake_sweep",
                )
                .await
        );
        let path = TurnViewReconciler::persisted_target_path(target).unwrap();

        assert_eq!(
            sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await,
            1
        );
        assert!(!path.exists());
        assert!(hourglass_removed(
            &shared.turn_view_reconciler,
            message.get()
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn held_native_residue_sweeps_reuse_the_decoded_history() {
        use crate::services::tui_input::human_frame::history::v2::{
            native::Disposition,
            native_support::{Fixture, history_reads},
        };
        use serde_json::json;

        let root = crate::config::TestRuntimeRootGuard::new();
        let history_path = root.path().join("runtime").join("injected_frames.json");
        let ns = "native-fixture";
        let channel = 1_200_000_000_300_000_000;
        for other in 1..=40 {
            Fixture::at(history_path.clone(), channel + other * 10, true);
        }
        let settled = Fixture::at(history_path.clone(), channel, true);
        let executed = Fixture::outcome(Disposition::Executed);
        settled
            .history
            .record_native_outcome(ns, &settled.ticket, &executed)
            .unwrap();
        settled
            .history
            .ack_native_cleanup(ns, &settled.ticket, &executed)
            .unwrap();
        settled.history.project(&json!({
            "namespace": ns, "terminal_identities": [{"identity": settled.ticket.key["identity"]}],
        })).unwrap();
        Fixture::at_execution(history_path.clone(), channel, true, "incarnation-2");

        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = 2;
        let (channel, message) = (ChannelId::new(channel), MessageId::new(channel + 1));
        let target = TurnViewTarget::intake_user_message(channel, message);
        assert!(
            shared
                .turn_view_reconciler
                .note_turn_started(
                    &shared,
                    target,
                    TurnViewOwner::for_message(channel, message, 1),
                    TurnViewIdentity::IntakeShared,
                    "test_intake_sweep",
                )
                .await
        );
        let path = TurnViewReconciler::persisted_target_path(target).unwrap();
        tokio::time::sleep(Duration::from_millis(2_100)).await;

        assert_eq!(
            sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await,
            0
        );
        let warm = history_reads(&history_path);
        for _ in 0..10 {
            assert_eq!(
                sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await,
                0
            );
        }
        assert!(path.exists(), "the live copy keeps holding the residue");
        assert_eq!(
            history_reads(&history_path),
            warm,
            "a held residue must not reread the unchanged history on every sweep"
        );
    }

    #[tokio::test]
    async fn intake_retention_unknown_channel_logs_once() {
        use crate::services::discord::test_fixtures::{age_file, discord_http::MockDiscord};
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let discord = await_within(
            MockDiscord::start_with(Arc::new(|method, path| {
                (method == axum::http::Method::DELETE).then(|| {
                    if path.contains("/channels/51/") {
                        (
                            404,
                            serde_json::json!({"code": 10003, "message": "Unknown Channel"}),
                        )
                    } else {
                        (
                            503,
                            serde_json::json!({"code": 0, "message": "Service Unavailable"}),
                        )
                    }
                })
            })),
            WAIT_CAP,
        )
        .await;
        shared
            .turn_view_reconciler
            .use_test_reaction_http(discord.http.clone());

        let cases = [
            (52, &["WARN", "WARN"][..], true),
            (51, &["INFO"][..], false),
        ];
        let paths = cases.map(|(channel, _, _)| {
            let target = TurnViewTarget::intake_user_message(
                ChannelId::new(channel),
                MessageId::new(940_000_000_000_000 + channel),
            );
            let path = write_pending_target(&shared, target);
            age_file(&path, 8 * 24 * 60 * 60);
            path
        });
        let log = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let capture = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(log.reopen().unwrap())
                .finish(),
        );
        for expected_cleared in [1, 0] {
            let cleared = await_within(
                sweep_orphan_tui_anchor_reactions(&shared, &shared.provider),
                WAIT_CAP,
            )
            .await;
            assert_eq!(cleared, expected_cleared);
        }
        drop(capture);

        let logs = fs::read_to_string(log.path()).unwrap();
        for ((channel, levels, retained), path) in cases.into_iter().zip(paths) {
            assert_eq!(path.exists(), retained);
            let calls = discord.calls_for(channel);
            assert_eq!(calls.len(), levels.len(), "{calls:?}");
            assert!(
                calls
                    .iter()
                    .all(|call| call.starts_with("DELETE ") && call.contains("/reactions/")),
                "{calls:?}"
            );
            let channel_field = format!("channel_id={channel} ");
            let observed: Vec<_> = logs
                .lines()
                .filter(|line| {
                    line.contains("turn view reaction apply failed")
                        && line.contains(&channel_field)
                })
                .filter_map(|line| line.split_whitespace().next())
                .collect();
            assert_eq!(observed, levels, "{logs}");
        }
    }

    #[tokio::test]
    async fn runtime_hygiene_owner_intake_keeps_uncertain_pending_and_abort_evidence() {
        let root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = shared.provider.as_str();
        let pending =
            crate::services::discord::runtime_store::tui_direct_pending_start_root().unwrap();
        let abort =
            crate::services::discord::runtime_store::tui_direct_abort_marker_root().unwrap();
        fs::create_dir_all(&pending).unwrap();
        fs::create_dir_all(&abort).unwrap();
        let filenames = |channel, anchor| format!("{provider}_{channel}_{anchor}.json");
        let valid = crate::services::discord::tui_direct_pending_start::TuiDirectPendingStart {
            provider: provider.into(),
            channel_id: 71,
            anchor_message_id: 171,
            ..Default::default()
        };
        fs::write(
            pending.join(filenames(71, 171)),
            serde_json::to_vec(&valid).unwrap(),
        )
        .unwrap();
        fs::create_dir(pending.join(filenames(72, 172))).unwrap();
        let malformed = abort.join(filenames(73, 173));
        fs::write(&malformed, "{broken json").unwrap();
        let mismatched = abort.join(filenames(74, 174));
        fs::write(
            &mismatched,
            serde_json::json!({
                "provider": provider, "channel_id": 74, "anchor_message_id": 175,
                "tmux_session_name": "test-abort-session", "aborted_at_ms": 1,
            })
            .to_string(),
        )
        .unwrap();

        let paths: Vec<_> = (71..=75)
            .map(|channel| {
                let target = TurnViewTarget::intake_user_message(
                    ChannelId::new(channel),
                    MessageId::new(channel + 100),
                );
                let path = write_pending_target(&shared, target);
                crate::services::discord::test_fixtures::age_file(&path, 8 * 24 * 60 * 60);
                path
            })
            .collect();

        let cleared = sweep_orphan_tui_anchor_reactions(&shared, &shared.provider).await;
        assert_eq!(
            fs::read_to_string(malformed.with_extension("json.bad")).unwrap(),
            "{broken json"
        );
        assert!(mismatched.exists());
        assert!(!paths[4].exists());
        for (path, reason) in paths.iter().zip([
            "valid pending-start",
            "unreadable pending-start",
            "quarantined abort marker",
            "mismatched abort marker",
        ]) {
            assert!(path.exists(), "{reason} must block deletion");
        }
        assert_eq!(cleared, 1);
        drop(root);
    }

    /// A real inflight hold appearing during the target-lock wait preserves the anchor.
    #[tokio::test]
    async fn inflight_during_target_lock_wait_blocks_removal() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = 6_325_408_003;
        aged_pending_anchor(&shared, channel, 18_003);
        let before = anchor_fingerprint(channel, 18_003);
        let lock = shared
            .turn_view_reconciler
            .target_lock(anchor_target(channel, 18_003));
        let held = lock.lock().await;
        let sweep = sweep_orphan_tui_anchor_reactions(&shared, &shared.provider);
        tokio::pin!(sweep);
        assert!(
            futures::poll!(&mut sweep).is_pending(),
            "sweep parks on the target lock"
        );
        let state = crate::services::discord::inflight::InflightTurnState::new(
            shared.provider.clone(),
            channel,
            None,
            1,
            18_003,
            18_004,
            "live prompt".into(),
            None,
            Some("live-legacy-hold".into()),
            None,
            None,
            0,
        );
        crate::services::discord::inflight::save_inflight_state(&state).unwrap();
        drop(held);

        assert_eq!(sweep.await, 0);
        assert!(!hourglass_removed(&shared.turn_view_reconciler, 18_003));
        assert!(before.is_some() && anchor_fingerprint(channel, 18_003) == before);
    }
}
