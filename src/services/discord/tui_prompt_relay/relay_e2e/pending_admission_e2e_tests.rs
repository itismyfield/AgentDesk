//! Observe every reaction request, including transient Pending before a refused claim.

use super::{AbortOnDrop, CHANNEL_ID, RelayE2eHarness, discord_mock::USER_ID};
use crate::services::discord::router::message_handler::{IntakeRequest, execute_intake_turn_core};
use crate::services::discord::{self, SharedData, turn_view_reconciler as view};
use crate::services::provider::CancelToken;
use poise::serenity_prelude::{MessageId, UserId};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::Notify;

const MESSAGE: u64 = 940_487_400_051_910;
const PENDING: &str = "%E2%8F%B3";
const QUEUED: &str = "%F0%9F%93%AC";
const DEADLINE: Duration = Duration::from_secs(20);

#[derive(Clone, Debug)]
struct Effect {
    method: axum::http::Method,
    path: String,
    active: Option<MessageId>,
}

pub(super) struct EffectProbe {
    shared: Weak<SharedData>,
    history: Mutex<Vec<Effect>>,
    hold_channel: AtomicBool,
    arrived: Notify,
    release: Notify,
}

impl EffectProbe {
    pub(super) async fn observe(&self, method: &axum::http::Method, path: &str) {
        if path.contains("/reactions") {
            let shared = self.shared.upgrade().expect("live fixture");
            let snapshot = shared
                .mailbox(super::serenity::ChannelId::new(CHANNEL_ID))
                .snapshot()
                .await;
            self.history.lock().unwrap().push(Effect {
                method: method.clone(),
                path: path.into(),
                active: snapshot.active_user_message_id,
            });
        }
        if method == axum::http::Method::GET
            && path == format!("/api/v10/channels/{CHANNEL_ID}")
            && self.hold_channel.swap(false, Ordering::SeqCst)
        {
            self.arrived.notify_one();
            self.release.notified().await;
        }
    }

    fn effects(&self) -> Vec<Effect> {
        self.history.lock().unwrap().clone()
    }

    fn assert_queue_only(&self, emoji: &str) {
        self.assert_no_pending();
        let history = self.effects();
        assert!(
            history.iter().all(|effect| effect.path.contains(emoji)),
            "only the authoritative queue marker: {history:?}"
        );
        assert_eq!(
            history
                .iter()
                .filter(|effect| effect.method == axum::http::Method::PUT)
                .count(),
            1,
            "one queue marker add: {history:?}"
        );
    }

    fn assert_no_pending(&self) {
        let history = self.effects();
        assert!(
            history.iter().all(|e| !e.path.contains(PENDING)),
            "refused admission must never emit Pending, even transiently: {history:?}"
        );
    }
}

fn observe(h: &RelayE2eHarness, hold_channel: bool) -> Arc<EffectProbe> {
    h.shared
        .http
        .cached_serenity_ctx
        .set(h.ctx.clone())
        .expect("install mock HTTP");
    h.shared.turn_view_reconciler.enable_test_http_reactions();
    let probe = Arc::new(EffectProbe {
        shared: Arc::downgrade(&h.shared),
        history: Mutex::new(Vec::new()),
        hold_channel: AtomicBool::new(hold_channel),
        arrived: Notify::new(),
        release: Notify::new(),
    });
    *h.mock.admission_probe.lock().unwrap() = Some(probe.clone());
    probe
}

fn intake(h: &RelayE2eHarness) -> AbortOnDrop<Result<(), discord::Error>> {
    intake_with(h, MESSAGE, "admission effect boundary", false)
}

fn intake_with(
    h: &RelayE2eHarness,
    message: u64,
    text: &str,
    merge_consecutive: bool,
) -> AbortOnDrop<Result<(), discord::Error>> {
    let (shared, http) = (h.shared.clone(), h.ctx.http.clone());
    let request = IntakeRequest {
        intake_outbox_id: None,
        channel_id: h.channel_id,
        user_msg_id: MessageId::new(message),
        source_message_ids: Vec::new(),
        busy_followup_retry_user_msg_id: MessageId::new(message),
        request_owner: UserId::new(USER_ID),
        request_owner_name: "fixture".into(),
        user_text: text.into(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(true),
        turn_kind: discord::TurnKind::Foreground,
        preserve_on_cancel: false,
    };
    AbortOnDrop(Some(tokio::spawn(async move {
        execute_intake_turn_core(&http, &shared, "test-token", request, Vec::new())
            .await
            .map(|_| ())
    })))
}

async fn finish(task: &mut AbortOnDrop<Result<(), discord::Error>>) -> Result<(), discord::Error> {
    tokio::time::timeout(DEADLINE, task.0.as_mut().unwrap())
        .await
        .expect("intake deadline")
        .expect("intake task")
}

async fn claim(h: &RelayE2eHarness, message: u64) {
    assert!(
        h.shared
            .mailbox(h.channel_id)
            .try_start_turn(
                Arc::new(CancelToken::new()),
                UserId::new(USER_ID),
                MessageId::new(message),
            )
            .await,
        "fixture claim"
    );
}

async fn pending_start(h: &RelayE2eHarness) -> view::TurnStartAttempt {
    view::note_intake_turn_started_current_with_attempt(
        &h.shared,
        &h.ctx.http,
        h.channel_id,
        MessageId::new(MESSAGE),
        "admitted_fixture",
    )
    .await
    .attempt()
    .expect("admitted attempt")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_claim_emits_one_pending_then_post_failure_releases() {
    let h = RelayE2eHarness::start().await;
    let probe = observe(&h, false);
    let arrived = h.mock.first_placeholder_arrived.notified();
    tokio::pin!(arrived);
    arrived.as_mut().enable();
    let mut task = intake(&h);
    tokio::time::timeout(DEADLINE, &mut arrived)
        .await
        .expect("placeholder reached");
    let history = probe.effects();
    let pending: Vec<_> = history
        .iter()
        .filter(|e| e.path.contains(PENDING))
        .collect();
    assert_eq!(
        pending.len(),
        1,
        "one Pending effect after admission: {history:?}"
    );
    assert_eq!(pending[0].method, axum::http::Method::PUT);
    assert_eq!(
        pending[0].active,
        Some(MessageId::new(MESSAGE)),
        "Pending precedes the mailbox claim"
    );
    h.release_held_placeholder();
    assert!(
        finish(&mut task).await.is_err(),
        "placeholder failure propagated"
    );
    assert!(
        h.mailbox().await.cancel_token.is_none(),
        "post-admission unwind releases"
    );
    assert_eq!(
        probe
            .effects()
            .iter()
            .filter(|e| e.method == axum::http::Method::PUT && e.path.contains(PENDING))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_rollback_preserves_newly_admitted_successor_pending() {
    let h = RelayE2eHarness::start().await;
    let probe = observe(&h, false);
    claim(&h, MESSAGE).await;
    let old = pending_start(&h).await;
    h.shared
        .mailbox(h.channel_id)
        .finish_turn(discord::queue_persistence_context(
            &h.shared,
            &h.data.provider,
            h.channel_id,
        ))
        .await;
    let arrived = h.mock.first_placeholder_arrived.notified();
    tokio::pin!(arrived);
    arrived.as_mut().enable();
    let mut task = intake(&h);
    tokio::time::timeout(DEADLINE, &mut arrived)
        .await
        .expect("successor admitted");
    let before = probe.effects().len();
    view::note_intake_start_rolled_back_to_queued_current(
        &h.shared,
        h.channel_id,
        MessageId::new(MESSAGE),
        old,
        "late_old_rollback",
    )
    .await;
    assert_eq!(
        probe.effects().len(),
        before,
        "old rollback removed successor Pending: {:?}",
        probe.effects()
    );
    assert_eq!(
        h.mailbox().await.active_user_message_id,
        Some(MessageId::new(MESSAGE))
    );
    h.release_held_placeholder();
    assert!(finish(&mut task).await.is_err());
}
