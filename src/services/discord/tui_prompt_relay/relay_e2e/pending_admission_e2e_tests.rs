use super::{CHANNEL_ID, RelayE2eHarness, discord_mock::USER_ID};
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

async fn start_waiting(h: &RelayE2eHarness, message: u64, text: &str) -> impl Sized {
    use crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::discord::router::{
        IntakeDeps, message_handler::OwnerTurn, start_owner_front,
    };
    let (shared, channel, provider) = (&h.shared, h.channel_id, &h.data.provider);
    set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let mailbox = shared.mailbox(channel);
    let queue = discord::queue_persistence_context(shared, provider, channel);
    mailbox.v2_ensure_channel(&queue, channel).await.unwrap();
    mailbox.clear_or_refused(queue).await.unwrap();
    let input = serde_json::from_value(serde_json::json!({
        "author_id": USER_ID, "message_id": message, "channel_id": channel.get(),
        "queued_generation": 1, "text": text
    }))
    .unwrap();
    let ticket = message.to_string();
    mailbox.v2_admit_ticket(input, ticket).await.unwrap();
    let (owner, settled) = OwnerTurn::claimed_for_test(shared, channel).await;
    let input = crate::services::turn_orchestrator::pending_queue_item_to_intervention(
        owner.front().1.clone(),
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    let deps = IntakeDeps {
        http: &h.ctx.http,
        cache: None,
        ctx_for_chained_dispatch: Some(&h.ctx),
        shared,
        token: "test-token",
    };
    let at = (provider.clone(), channel);
    let start = Box::pin(start_owner_front(
        &deps,
        at,
        &input,
        "fixture".into(),
        owner,
    ));
    tokio::time::timeout(DEADLINE, start)
        .await
        .expect("start deadline")
        .unwrap();
    settled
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
    let _hosted = h.host_ready().await;
    let probe = observe(&h, false);
    let _settled = start_waiting(&h, MESSAGE, "admission effect boundary").await;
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
    let _hosted = discord::health::HostedReadyChannel::claude(THREAD);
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
        let _settled = start_waiting(&h, MESSAGE + turn as u64, "fix this").await;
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
async fn late_attempt_clear_preserves_newly_admitted_successor_pending() {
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
    let successor = pending_start(&h).await;
    assert_ne!(old, successor);
    let before = probe.effects();
    let pending = before
        .iter()
        .rfind(|e| e.path.contains(PENDING))
        .expect("pending reaction");
    assert_eq!(pending.method, axum::http::Method::PUT);
    assert!(
        view::note_intake_turn_cleared_current_if_attempt_matches(
            &h.shared,
            &h.ctx.http,
            h.channel_id,
            MessageId::new(MESSAGE),
            Some(old),
            "attachment_prepare_failed",
        )
        .await
    );
    assert_eq!(
        probe.effects().len(),
        before.len(),
        "old clear changed successor reactions: {:?}",
        probe.effects()
    );
    assert_eq!(
        h.mailbox().await.active_user_message_id,
        Some(MessageId::new(MESSAGE))
    );
}
