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
    message_reads: Mutex<Vec<String>>,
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
        if method == axum::http::Method::GET && path.contains("/messages/") {
            self.message_reads.lock().unwrap().push(path.into());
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
        message_reads: Mutex::new(Vec::new()),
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
        dm_hint: Some(false),
        turn_kind: discord::TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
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

#[tokio::test]
async fn accepted_claim_emits_one_pending_then_a_refused_launch_releases_pg() {
    let mut db = None;
    let mut h = RelayE2eHarness::start_bound_on(async {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        db = Some(fixture);
        pool
    })
    .await;
    let _herdr = h.host_ready().await;
    let probe = observe(&h, false);
    let mut task = intake(&h);
    finish(&mut task).await.unwrap();
    let released = super::wait_until(DEADLINE, {
        let shared = h.shared.clone();
        let channel = h.channel_id;
        move || {
            let shared = shared.clone();
            Box::pin(async move {
                discord::mailbox_snapshot(&shared, channel)
                    .await
                    .cancel_token
                    .is_none()
            })
        }
    })
    .await;
    assert!(released, "post-admission unwind releases");
    let history = probe.effects();
    let pending: Vec<_> = history
        .iter()
        .filter(|e| e.method == axum::http::Method::PUT && e.path.contains(PENDING))
        .collect();
    assert_eq!(
        pending.len(),
        1,
        "one Pending effect after admission: {history:?}"
    );
    assert_eq!(
        pending[0].active,
        Some(MessageId::new(MESSAGE)),
        "Pending precedes the mailbox claim"
    );
}

#[tokio::test]
async fn only_a_new_thread_session_reads_the_message_that_opened_the_thread_pg() {
    const THREAD: u64 = MESSAGE - 100;
    const RESUMED: &str = "10926000-0000-4000-8000-000000000001";
    let mut db = None;
    let mut h = RelayE2eHarness::start_bound_on(async {
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        db = Some(fixture);
        pool
    })
    .await;
    let thread = super::ChannelId::new(THREAD);
    let cwd = h.root.path().to_str().unwrap().to_owned();
    h.mock.add_thread(THREAD, CHANNEL_ID);
    discord::rebind_channel_session(&h.shared, thread, &cwd, RESUMED).await;
    h._hosting = None;
    {
        let mut core = h.shared.core.lock().await;
        let session = core.sessions.get_mut(&thread).unwrap();
        session.channel_name = Some("relay-e2e-cc".into());
        session.restore_provider_session(None);
    }
    let _herdr = discord::health::HerdrReadyChannel::claude(THREAD);
    h.channel_id = thread;
    let probe = observe(&h, false);
    let starter = format!("/api/v10/channels/{CHANNEL_ID}/messages/{THREAD}");
    let mut reads = Vec::new();
    for (turn, name) in ["starter missing", "starter present", "resumed session"]
        .into_iter()
        .enumerate()
    {
        match turn {
            1 => h
                .mock
                .seed_history_message(super::discord_mock::history_message_json(
                    THREAD,
                    "the login page is broken",
                    false,
                )),
            2 => {
                discord::rebind_channel_session(&h.shared, thread, &cwd, RESUMED).await;
            }
            _ => {}
        }
        probe.message_reads.lock().unwrap().clear();
        probe.history.lock().unwrap().clear();
        let mut task = intake_with(&h, MESSAGE + turn as u64, "fix this", false);
        finish(&mut task).await.unwrap();
        let released = super::wait_until(DEADLINE, {
            let shared = h.shared.clone();
            move || {
                let shared = shared.clone();
                Box::pin(async move {
                    discord::mailbox_snapshot(&shared, thread)
                        .await
                        .cancel_token
                        .is_none()
                })
            }
        })
        .await;
        assert!(released, "{name}: the turn ends");
        assert!(
            probe
                .effects()
                .iter()
                .any(|e| e.method == axum::http::Method::PUT && e.path.contains(PENDING)),
            "{name}: the turn was claimed"
        );
        let selected = h.shared.core.lock().await.sessions[&thread]
            .session_id
            .clone();
        assert_eq!(
            selected.as_deref(),
            (turn == 2).then_some(RESUMED),
            "{name}"
        );
        let seen = probe.message_reads.lock().unwrap();
        reads.push(seen.iter().filter(|path| **path == starter).count());
    }
    assert_eq!(reads, [1, 1, 0]);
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
    claim(&h, MESSAGE).await;
    pending_start(&h).await;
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
}
