use crate::domain::ids::UserId;
use std::collections::{HashMap, VecDeque};
use std::io::Write;

use futures::future::BoxFuture;

use super::super::fixtures::new_retry_state;
use super::*;
use crate::services::chat::outbound::completed_turn_ledger;
use crate::services::chat::queue::mailbox_enqueue_observed_intervention as observed_enqueue;
use crate::services::chat::shared_state::catch_up_retry::{
    CatchUpRetryState, take_catch_up_retry_checkpoint_after_queue_drain,
};
use crate::services::chat::{self, MailboxEnqueueOutcome, SharedData};
use crate::services::turn_orchestrator::{ClaimObservation, EnqueueRefusalReason};
#[path = "frontier_sweep_tests/dispatch_retirement_tests.rs"]
mod dispatch_retirement_tests;
#[path = "frontier_sweep_tests/scanner_progress_tests.rs"]
mod scanner_progress_tests;

#[derive(Clone, Copy)]
enum Hook {
    PreQueue,
    Defer,
    AbsorbInto(MessageId),
    AbsorbAndEnd(MessageId),
}

#[derive(Debug)]
struct FetchRecord {
    channel_id: ChannelId,
    request: CatchUpFetchRequest,
    returned: Vec<u64>,
}

type EnqueueRecord = (u64, bool, Option<EnqueueRefusalReason>);

struct StrictApi {
    unowned: bool,
    discovery_http: Option<Arc<serenity::Http>>,
    binding_http: Option<Arc<serenity::Http>>,
    fetch_failure: Option<(bool, String)>,
    before_scan: Mutex<Option<futures::future::BoxFuture<'static, ()>>>,
    before_recent: Mutex<Option<futures::future::BoxFuture<'static, ()>>>,
    before_fetch: Mutex<Option<(ChannelId, futures::future::BoxFuture<'static, ()>)>>,
    bindings: Mutex<Vec<ChannelId>>,
    shared: Arc<SharedData>,
    channels: HashMap<ChannelId, Vec<(serenity::Message, usize)>>,
    hooks: Mutex<HashMap<u64, VecDeque<Hook>>>,
    fetches: Mutex<Vec<FetchRecord>>,
    enqueues: Mutex<Vec<EnqueueRecord>>,
}

impl StrictApi {
    fn new(shared: &Arc<SharedData>) -> Self {
        Self {
            unowned: false,
            discovery_http: None,
            binding_http: None,
            fetch_failure: None,
            before_scan: Mutex::new(None),
            before_recent: Mutex::new(None),
            before_fetch: Mutex::new(None),
            bindings: Mutex::new(Vec::new()),
            shared: Arc::clone(shared),
            channels: HashMap::new(),
            hooks: Mutex::new(HashMap::new()),
            fetches: Mutex::new(Vec::new()),
            enqueues: Mutex::new(Vec::new()),
        }
    }

    fn with_history(mut self, channel_id: ChannelId, messages: Vec<serenity::Message>) -> Self {
        let entries = self.channels.entry(channel_id).or_default();
        entries.extend(messages.into_iter().map(|message| (message, 0)));
        self
    }

    fn arriving_at(mut self, fetch_call: usize, message: serenity::Message) -> Self {
        let entries = self
            .channels
            .entry(ids::channel_id(message.channel_id))
            .or_default();
        entries.push((message, fetch_call));
        self
    }

    fn with_hooks(self, message_id: MessageId, hooks: &[Hook]) -> Self {
        let queue = hooks.iter().copied().collect();
        self.hooks.lock().unwrap().insert(message_id.get(), queue);
        self
    }

    fn fetch_log(&self) -> Vec<(ChannelId, CatchUpFetchRequest, Vec<u64>)> {
        let fetches = self.fetches.lock().unwrap();
        let rows = fetches.iter();
        rows.map(|f| (f.channel_id, f.request, f.returned.clone()))
            .collect()
    }

    fn enqueue_log(&self) -> Vec<EnqueueRecord> {
        self.enqueues.lock().unwrap().clone()
    }
}

impl CatchUpDiscordApi for StrictApi {
    fn discord_http(&self) -> Option<&Arc<serenity::Http>> {
        self.discovery_http.as_ref()
    }

    fn current_user_id(&self) -> BoxFuture<'_, Result<Option<u64>, String>> {
        Box::pin(async move {
            let before = self.before_scan.lock().unwrap().take();
            if let Some(before) = before {
                before.await;
            }
            Ok(Some(CURRENT_BOT_ID))
        })
    }

    fn resolve_runtime_channel_binding_status<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, RuntimeChannelBindingStatus> {
        Box::pin(async move {
            self.bindings.lock().unwrap().push(channel_id);
            if let Some(http) = &self.binding_http {
                return chat::resolve_runtime_channel_binding_status(
                    &crate::services::chat::outbound::channel::turn_io(http),
                    provider,
                    channel_id,
                )
                .await;
            }
            if self.unowned {
                RuntimeChannelBindingStatus::Unowned
            } else {
                RuntimeChannelBindingStatus::Owned
            }
        })
    }

    fn fetch_messages(
        &self,
        channel_id: ChannelId,
        request: CatchUpFetchRequest,
    ) -> BoxFuture<'_, Result<Vec<serenity::Message>, FetchError>> {
        Box::pin(async move {
            let before = {
                let mut pending = self.before_fetch.lock().unwrap();
                if pending
                    .as_ref()
                    .is_some_and(|(channel, _)| *channel == channel_id)
                {
                    pending.take()
                } else {
                    None
                }
            };
            if let Some((_, before)) = before {
                before.await;
            }
            if request.cursor.is_none() {
                let before_recent = self.before_recent.lock().unwrap().take();
                if let Some(before_recent) = before_recent {
                    before_recent.await;
                }
            }
            if let Some((recent_only, error)) = &self.fetch_failure
                && (!recent_only || request.cursor.is_none())
            {
                return Err(error.clone().into());
            }
            let mut fetches = self.fetches.lock().unwrap();
            let call = fetches.len();
            let visible = self
                .channels
                .get(&channel_id)
                .into_iter()
                .flatten()
                .filter(|(_, from)| call >= *from)
                .map(|(message, _)| message);
            let page = history_page(visible, request);
            fetches.push(FetchRecord {
                channel_id,
                request,
                returned: page.iter().map(|message| message.id.get()).collect(),
            });
            Ok(page)
        })
    }

    fn enqueue_intervention<'a>(
        &'a self,
        shared: &'a Arc<SharedData>,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        intervention: Intervention,
        observed: ClaimObservation,
    ) -> BoxFuture<'a, MailboxEnqueueOutcome> {
        Box::pin(async move {
            let message_id = intervention.message_id;
            let enqueue = |intervention| {
                let observed = Some(observed);
                observed_enqueue(shared, provider, channel_id, intervention, observed)
            };
            let hook = (self.hooks.lock().unwrap().get_mut(&message_id.get()))
                .and_then(VecDeque::pop_front);
            let outcome = match hook {
                Some(Hook::Defer) => MailboxEnqueueOutcome {
                    enqueued: false,
                    merged: false,
                    refusal_reason: Some(EnqueueRefusalReason::ActorUnreachable),
                    persistence_error: None,
                    owner_pending: false,
                },
                Some(Hook::PreQueue) => {
                    let live = chat::mailbox_enqueue_intervention;
                    let first = live(shared, provider, channel_id, intervention.clone()).await;
                    assert!(first.enqueued);
                    enqueue(intervention).await
                }
                Some(Hook::AbsorbInto(primary)) => {
                    let absorbed = [message_id];
                    absorbed_active_tests::absorb_and_claim(
                        shared, provider, channel_id, &absorbed, primary,
                    )
                    .await;
                    enqueue(intervention).await
                }
                Some(Hook::AbsorbAndEnd(primary)) => {
                    claim_cas_tests::absorb_and_end(
                        shared, provider, channel_id, message_id, primary,
                    )
                    .await;
                    enqueue(intervention).await
                }
                None => enqueue(intervention).await,
            };
            let record = (message_id.get(), outcome.enqueued, outcome.refusal_reason);
            self.enqueues.lock().unwrap().push(record);
            outcome
        })
    }
}

struct Fixture {
    root: ScopedRuntimeRoot,
    shared: Arc<SharedData>,
    provider: ProviderKind,
}

impl Fixture {
    async fn new() -> Self {
        let root = scoped_runtime_root();
        Self {
            root,
            shared: Self::fresh_shared(ProviderKind::Claude).await,
            provider: ProviderKind::Claude,
        }
    }

    async fn fresh_shared(provider: ProviderKind) -> Arc<SharedData> {
        let mut shared = chat::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = provider;
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(OWNER_ID);
            settings.allow_all_users = true;
        }
        shared
    }

    async fn restart(&mut self) {
        self.shared = Self::fresh_shared(self.provider.clone()).await;
    }

    fn seed_checkpoint(&self, channel_id: ChannelId, checkpoint: MessageId) {
        write_checkpoint(
            self.root.path(),
            &self.provider,
            channel_id,
            checkpoint.get(),
        );
        (self.shared.last_message_ids).insert(channel_id, checkpoint.get());
    }

    fn surfaces(&self, channel_id: ChannelId) -> (Option<u64>, Option<u64>) {
        let path = checkpoint_path(self.root.path(), &self.provider, channel_id);
        let disk = std::fs::read_to_string(path).ok();
        let memory = self.shared.last_message_ids.get(&channel_id).map(|id| *id);
        (
            memory,
            disk.map(|raw| raw.trim().parse().expect("numeric checkpoint")),
        )
    }

    fn pending(&self, channel_id: ChannelId) -> Option<CatchUpRetryState> {
        let entry = self.shared.catch_up_retry_pending.get(&channel_id);
        entry.map(|state| *state)
    }

    async fn sweep(&self, api: &StrictApi) {
        #[cfg(unix)]
        let _ready = crate::services::chat::catch_up::fixtures::ready_many_for_recovery_tests(
            &api.channels
                .keys()
                .map(|channel| channel.get())
                .collect::<Vec<_>>(),
        );
        run_catch_up_sweep(CatchUpDeps::new(api, &self.shared, &self.provider)).await;
    }

    async fn retry_sweep(&self, api: &StrictApi, channel_id: ChannelId) {
        #[cfg(unix)]
        let _ready =
            crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel_id);
        let pending = HashSet::from([channel_id]);
        let deps = CatchUpDeps::new(api, &self.shared, &self.provider);
        run_catch_up_sweep(deps.with_pending_retry_channels(&pending)).await;
    }

    async fn queue(&self, channel_id: ChannelId, message_id: MessageId) {
        queue(&self.shared, &self.provider, channel_id, message_id).await;
    }
}

async fn queue(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    message_id: MessageId,
) {
    let intervention = queued_intervention(message_id, 0);
    crate::services::chat::catch_up::fixtures::seed_queue_for_tests(
        shared,
        provider,
        channel_id,
        intervention,
    )
    .await;
}

fn id(sequence: u64, age_secs: u64) -> MessageId {
    message_id_with_age(sequence, Duration::from_secs(age_secs))
}

fn human(channel_id: ChannelId, message_id: MessageId) -> serenity::Message {
    let text = format!("request {}", message_id.get());
    discord_message(channel_id, message_id, HUMAN_ID, false, &text)
}

fn own_reply(channel_id: ChannelId, message_id: MessageId) -> serenity::Message {
    discord_message(channel_id, message_id, CURRENT_BOT_ID, true, "bot reply")
}

fn foreign_bot(channel_id: ChannelId, message_id: MessageId) -> serenity::Message {
    discord_message(channel_id, message_id, INFO_BOT_ID, true, "status noise")
}

fn after(checkpoint: MessageId) -> CatchUpFetchRequest {
    CatchUpFetchRequest::new(50).after(checkpoint.get())
}

fn assert_phase1_read(api: &StrictApi, request: CatchUpFetchRequest, ids: &[MessageId]) {
    let log = api.fetch_log();
    let (_, first, returned) = log.first().expect("phase 1 fetched");
    assert_eq!(*first, request, "phase 1 request");
    for message_id in ids {
        assert!(
            returned.contains(&message_id.get()),
            "phase 1 saw {message_id}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn t1_t8_queue_only_message_holds_both_surfaces_and_keeps_retry_origin() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_501);
    let (checkpoint, m) = (id(1, 600), id(2, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    fx.queue(channel_id, m).await;
    let armed_at = Instant::now() - Duration::from_secs(5);
    let consumed = CatchUpRetryState {
        checkpoint: checkpoint.get(),
        fetch_failures: 1,
        deferred_rearms: 3,
        armed_at,
        phase2_range: None,
    };
    fx.shared
        .catch_up_retry_pending
        .insert(channel_id, consumed);
    let api = StrictApi::new(&fx.shared).with_history(
        channel_id,
        vec![own_reply(channel_id, checkpoint), human(channel_id, m)],
    );

    fx.retry_sweep(&api, channel_id).await;

    assert_phase1_read(&api, after(checkpoint), &[m]);
    let expected = (Some(checkpoint.get()), Some(checkpoint.get()));
    assert_eq!(
        fx.surfaces(channel_id),
        expected,
        "memory and disk stay before M"
    );
    assert_eq!(
        fx.pending(channel_id),
        Some(consumed),
        "the open barrier re-arms with the consumed origin and budgets unchanged"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn t2_later_terminal_and_accepted_messages_do_not_leap_m() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_502);
    let (checkpoint, m, terminal, n) = (id(1, 900), id(2, 700), id(3, 200), id(4, 30));
    fx.seed_checkpoint(channel_id, checkpoint);
    fx.queue(channel_id, m).await;
    let api = StrictApi::new(&fx.shared).with_history(
        channel_id,
        vec![
            own_reply(channel_id, checkpoint),
            human(channel_id, m),
            foreign_bot(channel_id, terminal),
            human(channel_id, n),
        ],
    );

    let logs = LogWriter::capture();

    fx.sweep(&api).await;

    let logs = logs.finish();
    assert_phase1_read(&api, after(checkpoint), &[m, terminal, n]);
    assert_eq!(api.enqueue_log().first(), Some(&(n.get(), true, None)));
    let expected = (Some(checkpoint.get()), Some(checkpoint.get()));
    assert_eq!(fx.surfaces(channel_id), expected);
    assert!(
        logs.contains("CATCH-UP: total 1 message(s) recovered across channels"),
        "the phase-1 total counts the accepted N with no durable write: {logs}"
    );
}

fn accepted(api: &StrictApi) -> Vec<u64> {
    let log = api.enqueue_log().into_iter();
    log.filter(|(_, ok, _)| *ok).map(|(id, ..)| id).collect()
}

#[tokio::test(flavor = "current_thread")]
async fn t9_m_discarded_by_clear_is_not_recovered() {
    let channel_id = ChannelId::new(4_603_522);
    let fx = Fixture::new().await;
    let (checkpoint, m) = (id(1, 600), id(3, 120));
    fx.seed_checkpoint(channel_id, checkpoint);
    fx.queue(channel_id, m).await;
    let history = vec![own_reply(channel_id, checkpoint), human(channel_id, m)];
    let first = StrictApi::new(&fx.shared).with_history(channel_id, history.clone());
    fx.sweep(&first).await;
    let held = fx.pending(channel_id).expect("barrier kept a retry");
    assert_eq!(held.checkpoint, checkpoint.get());

    let discard = super::super::scan_progress::clear_channel_discarding_catch_up_backlog;
    discard(&fx.shared, &fx.provider, channel_id).await;
    assert_eq!(fx.pending(channel_id), None, "/clear drops the retry");

    let second = StrictApi::new(&fx.shared).with_history(channel_id, history);
    fx.sweep(&second).await;
    assert_phase1_read(&second, after(m), &[]);
    assert_eq!(accepted(&second), Vec::<u64>::new());
    assert_eq!(fx.surfaces(channel_id), (Some(m.get()), Some(m.get())));
    assert_eq!(fx.pending(channel_id), None, "no residual barrier");
}

#[tokio::test(flavor = "current_thread")]
async fn t9c_clear_that_fails_to_persist_drops_the_retry_and_advances_the_checkpoint() {
    let fx = Fixture::new().await;
    let channel_id = ChannelId::new(4_603_525);
    let (checkpoint, m, active) = (id(1, 600), id(2, 120), id(3, 60));
    fx.seed_checkpoint(channel_id, checkpoint);
    fx.queue(channel_id, m).await;
    let token = Arc::new(crate::services::provider::CancelToken::new());
    let owner = UserId::new(HUMAN_ID);
    assert!(chat::mailbox_try_start_turn(&fx.shared, channel_id, token, owner, active).await);
    let retry = new_retry_state(checkpoint.get());
    fx.shared.catch_up_retry_pending.insert(channel_id, retry);
    let queue_file = crate::services::chat::runtime_store::discord_pending_queue_root()
        .expect("queue root")
        .join(fx.provider.as_str())
        .join(&fx.shared.token_hash)
        .join(format!("{}.json", channel_id.get()));
    std::fs::remove_file(&queue_file).unwrap();
    std::fs::create_dir(&queue_file).unwrap();

    let discard = super::super::scan_progress::clear_channel_discarding_catch_up_backlog;
    let cleared = discard(&fx.shared, &fx.provider, channel_id).await;

    assert_eq!(cleared.persistence.failed, ["queue_publish"]);
    assert!(cleared.discarded_message_ids.is_empty());
    assert!(queue_file.is_dir());
    assert_eq!(
        fx.surfaces(channel_id),
        (Some(checkpoint.get()), Some(checkpoint.get()))
    );
    assert_eq!(
        fx.pending(channel_id).unwrap().checkpoint,
        checkpoint.get(),
        "failed custody remains retryable"
    );
}

struct LogWriter(Arc<Mutex<Vec<u8>>>);

struct CapturedLogs {
    buffer: Arc<Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

impl LogWriter {
    fn capture() -> CapturedLogs {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || LogWriter(Arc::clone(&writer)))
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        let guard = tracing::subscriber::set_default(subscriber);
        CapturedLogs {
            buffer,
            _guard: guard,
        }
    }
}

impl CapturedLogs {
    fn finish(self) -> String {
        String::from_utf8(self.buffer.lock().unwrap().clone()).expect("utf-8 logs")
    }
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[path = "absorbed_active_tests.rs"]
mod absorbed_active_tests;
#[path = "claim_cas_tests.rs"]
mod claim_cas_tests;
#[path = "duplicate_race_tests.rs"]
mod duplicate_race_tests;

#[path = "merged_alias_tests.rs"]
mod merged_alias_tests;

#[cfg(unix)]
#[path = "owner_pending_recovery_tests.rs"]
mod owner_pending_recovery_tests;

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn imessage_waits_only_for_its_own_history_and_is_admitted_once_pg() {
    use crate::db::imsg_reply::read_obligation;
    use chat::connect::{register_candidates, restore_queued_work};
    use chat::status::{
        HumanInputRequest, hold_busy_channel, queue_texts, register_inject_runtime,
    };
    use serde_json::json;

    let mut fx = Fixture::new().await;
    let _role = fx.root.set_value("ADK_IMESSAGE_CHANNEL", "owner");
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let registry = Arc::new(chat::outbound::registry::new_registry());
    let channels = [7_800_261, 7_800_262, 7_800_263];
    let [first, slow, target] = channels.map(ChannelId::new);
    fx.shared = register_inject_runtime(&registry, &channels, Some(pool.clone())).await;
    let shared = &fx.shared;
    shared
        .restart
        .reconcile_done
        .store(false, Ordering::Release);
    let _busy = hold_busy_channel(shared, target.get()).await;
    let generation = chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let request = move || HumanInputRequest {
        channel_id: target,
        provider: ProviderKind::Claude,
        text: "one question".into(),
        author_id: 200,
        source: "imessage".into(),
        channel_name_hint: None,
        metadata: Some(json!({
            "human_input":{"source":"imessage","origin_id":"boot-guid","author_discord_user_id":"200"},
            "imessage_channel":{"channel":true,"origin":"boot-guid","agent":"personal",
                "channel_id":target.to_string(),"person":200,"hash":"boot-hash"}
        })),
    };
    let checkpoint = id(1, 200);
    let mut api = StrictApi::new(shared);
    let unread = [(first, id(4, 20)), (slow, id(3, 40)), (target, id(2, 60))];
    for (channel, reply) in unread {
        fx.seed_checkpoint(channel, checkpoint);
        api = api.with_history(
            channel,
            vec![own_reply(channel, checkpoint), own_reply(channel, reply)],
        );
    }
    let gateway = scanner_progress_tests::gateway(
        &[(first, Some(unread[0].1)), (slow, Some(unread[1].1))],
        &[],
    );
    let restore = async {
        restore_queued_work(shared, &fx.provider).await;
        assert!(shared.channel_restart_recovery_pending(target));
        for _ in 0..2 {
            let result = registry
                .admit_imessage(request(), None, None, async {
                    panic!("approval consumed before history recovery")
                })
                .await;
            assert!(result.is_err());
        }
        assert!(queue_texts(shared, target.get()).await.is_empty());
        assert!(read_obligation(&pool, "boot-guid").await.unwrap().is_none());
        assert_eq!(*shared.restart.live_history_waiters(), [target]);
    };
    let (owner, runtime) = (registry.clone(), shared.clone());
    *api.before_fetch.lock().unwrap() = Some((
        slow,
        Box::pin(async move {
            assert!(!runtime.restart.reconcile_done.load(Ordering::Acquire));
            assert!(runtime.channel_restart_recovery_pending(slow));
            assert!(!runtime.channel_restart_recovery_pending(target));
            for _ in 0..2 {
                assert!(
                    owner
                        .admit_imessage(request(), None, None, async { Ok(()) })
                        .await
                        .unwrap()
                );
            }
            assert_eq!(queue_texts(&runtime, target.get()).await, ["one question"]);
        }),
    ));
    let http = chat::outbound::bot_http::bot(&shared.http).unwrap();
    chat::catch_up::boot_catch_up_with_api(
        &http,
        &gateway,
        shared,
        &fx.provider,
        register_candidates,
        &api,
        restore,
    )
    .await;
    assert!(read_obligation(&pool, "boot-guid").await.unwrap().is_some());
    assert_eq!(queue_texts(shared, target.get()).await, ["one question"]);
    pool.close().await;
    db.drop().await;
}

#[path = "phase2_age_tests.rs"]
mod phase2_age_tests;

#[path = "frontier_sweep_tests/exhausted_recovery_tests"]
pub(super) mod exhausted_recovery_tests {
    use super::super::super::clock::CatchUpClock;
    use super::super::too_old_drop_pg_tests::{StoredDeadLetter, stored_dead_letters};
    use super::*;

    struct RecoveryClock(Mutex<(chrono::DateTime<chrono::Utc>, Instant)>);

    impl RecoveryClock {
        fn new() -> Self {
            Self(Mutex::new((chrono::Utc::now(), Instant::now())))
        }

        fn advance(&self, secs: u64) {
            let mut pair = self.0.lock().unwrap();
            pair.0 += chrono::Duration::seconds(i64::try_from(secs).unwrap());
            pair.1 += Duration::from_secs(secs);
        }

        fn message_id(&self, sequence: u64, age_secs: i64) -> MessageId {
            let wall = self.sample().0 - chrono::Duration::seconds(age_secs);
            let discord_ms = u64::try_from(wall.timestamp_millis() - 1_420_070_400_000).unwrap();
            MessageId::new((discord_ms << 22) | sequence)
        }
    }

    impl CatchUpClock for RecoveryClock {
        fn sample(&self) -> (chrono::DateTime<chrono::Utc>, Instant) {
            *self.0.lock().unwrap()
        }
    }

    struct RecordingApi {
        strict: StrictApi,
        outcomes: Mutex<Vec<(u64, bool, bool)>>,
        dead_letters: Mutex<Vec<crate::db::relay_dead_letter::RelayDeadLetterRecord>>,
        entry_barrier: Option<Arc<tokio::sync::Barrier>>,
        blocked_fetch: Option<(usize, Arc<tokio::sync::Notify>)>,
        utility_ids: Option<(UtilityBotUserIdResolution, UtilityBotUserIdResolution)>,
        first_binding_unknown: std::sync::atomic::AtomicBool,
        fail_after_cursor: Option<u64>,
        failed_fetches: Mutex<Vec<CatchUpFetchRequest>>,
    }

    impl RecordingApi {
        fn new(strict: StrictApi) -> Self {
            Self {
                strict,
                outcomes: Mutex::new(Vec::new()),
                dead_letters: Mutex::new(Vec::new()),
                entry_barrier: None,
                blocked_fetch: None,
                utility_ids: None,
                first_binding_unknown: std::sync::atomic::AtomicBool::new(false),
                fail_after_cursor: None,
                failed_fetches: Mutex::new(Vec::new()),
            }
        }

        fn accepted(&self, message_id: MessageId) -> usize {
            self.outcomes
                .lock()
                .unwrap()
                .iter()
                .filter(|(id, enqueued, failed)| *id == message_id.get() && *enqueued && !failed)
                .count()
        }
    }

    impl CatchUpDiscordApi for RecordingApi {
        fn current_user_id(&self) -> BoxFuture<'_, Result<Option<u64>, String>> {
            Box::pin(async move {
                if let Some(barrier) = &self.entry_barrier {
                    barrier.wait().await;
                }
                self.strict.current_user_id().await
            })
        }

        fn resolve_runtime_channel_binding_status<'a>(
            &'a self,
            provider: &'a ProviderKind,
            channel_id: ChannelId,
        ) -> BoxFuture<'a, RuntimeChannelBindingStatus> {
            Box::pin(async move {
                if self
                    .first_binding_unknown
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    return RuntimeChannelBindingStatus::Unknown;
                }
                self.strict
                    .resolve_runtime_channel_binding_status(provider, channel_id)
                    .await
            })
        }

        fn utility_bot_user_ids<'a>(
            &'a self,
            shared: &'a SharedData,
        ) -> BoxFuture<'a, (UtilityBotUserIdResolution, UtilityBotUserIdResolution)> {
            Box::pin(async move {
                if let Some(ids) = self.utility_ids {
                    ids
                } else {
                    self.strict.utility_bot_user_ids(shared).await
                }
            })
        }

        fn fetch_messages(
            &self,
            channel_id: ChannelId,
            request: CatchUpFetchRequest,
        ) -> BoxFuture<'_, Result<Vec<serenity::Message>, FetchError>> {
            Box::pin(async move {
                if self
                    .fail_after_cursor
                    .is_some_and(|cursor| request.cursor == Some(CatchUpFetchCursor::After(cursor)))
                {
                    self.failed_fetches.lock().unwrap().push(request);
                    return Err("temporary held-gap fetch failure".to_owned().into());
                }
                if let Some((call, entered)) = &self.blocked_fetch
                    && self.strict.fetch_log().len() == *call
                {
                    entered.notify_one();
                    std::future::pending::<()>().await;
                }
                self.strict.fetch_messages(channel_id, request).await
            })
        }

        fn enqueue_intervention<'a>(
            &'a self,
            shared: &'a Arc<SharedData>,
            provider: &'a ProviderKind,
            channel_id: ChannelId,
            intervention: Intervention,
            observed: ClaimObservation,
        ) -> BoxFuture<'a, MailboxEnqueueOutcome> {
            Box::pin(async move {
                let message_id = intervention.message_id.get();
                let outcome = self
                    .strict
                    .enqueue_intervention(shared, provider, channel_id, intervention, observed)
                    .await;
                self.outcomes.lock().unwrap().push((
                    message_id,
                    outcome.enqueued,
                    outcome.persistence_error.is_some(),
                ));
                outcome
            })
        }

        fn record_too_old_dead_letter<'a>(
            &'a self,
            pool: Option<&'a sqlx::PgPool>,
            record: crate::db::relay_dead_letter::RelayDeadLetterRecord,
        ) -> BoxFuture<'a, Option<crate::db::relay_dead_letter::TooOldRecordOutcome>> {
            Box::pin(async move {
                self.dead_letters.lock().unwrap().push(record.clone());
                if pool.is_some() {
                    crate::db::relay_dead_letter::record_too_old(pool, record).await
                } else {
                    Some(crate::db::relay_dead_letter::TooOldRecordOutcome::Inserted)
                }
            })
        }
    }

    fn api(
        shared: &Arc<SharedData>,
        channel_id: ChannelId,
        checkpoint: MessageId,
        messages: &[MessageId],
        phase2: bool,
    ) -> RecordingApi {
        let mut strict = StrictApi::new(shared);
        if phase2 {
            strict = strict.with_history(channel_id, vec![own_reply(channel_id, checkpoint)]);
        }
        for message_id in messages {
            strict = strict.arriving_at(usize::from(phase2), human(channel_id, *message_id));
        }
        RecordingApi::new(strict)
    }

    async fn periodic_sweep(
        api: &RecordingApi,
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        clock: &RecoveryClock,
    ) {
        #[cfg(unix)]
        let _ready = crate::services::chat::catch_up::fixtures::ready_many_for_recovery_tests(
            &api.strict
                .channels
                .keys()
                .map(|channel| channel.get())
                .collect::<Vec<_>>(),
        );
        let pending = super::super::super::collect_catch_up_retry_pending_channels(shared);
        let deps = CatchUpDeps::new(api, shared, provider).with_clock(clock);
        run_catch_up_sweep(deps.with_pending_retry_channels(&pending)).await;
    }

    fn assert_hold_excluded(fx: &Fixture, channel_id: ChannelId) {
        let hold = fx.pending(channel_id).expect("hold remains pending");
        assert_eq!(hold.deferred_rearms, 9);
        assert!(
            !super::super::super::collect_catch_up_retry_pending_channels(&fx.shared)
                .contains(&channel_id)
        );
        assert!(
            take_catch_up_retry_checkpoint_after_queue_drain(&fx.shared, channel_id, 0).is_none()
        );
        assert_eq!(
            fx.pending(channel_id),
            Some(hold),
            "queue drain cannot consume the hold"
        );
    }

    async fn fail_actual_queue_writes(
        fx: &Fixture,
        clock: &RecoveryClock,
        channel_id: ChannelId,
        a: MessageId,
        messages: &[MessageId],
        phase2: bool,
        attempts: u8,
    ) -> std::path::PathBuf {
        fx.seed_checkpoint(channel_id, a);
        let path = chat::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join(fx.provider.as_str())
            .join(&fx.shared.token_hash)
            .join(format!("{}.json", channel_id.get()));
        std::fs::create_dir_all(&path).unwrap();
        for attempt in 1..=attempts {
            if attempt > 1 {
                clock.advance(60);
            }
            let scan = api(&fx.shared, channel_id, a, messages, phase2);
            periodic_sweep(&scan, &fx.shared, &fx.provider, clock).await;
            assert_eq!(
                *scan.outcomes.lock().unwrap(),
                [(messages[0].get(), false, true)]
            );
            assert_eq!(fx.surfaces(channel_id), (Some(a.get()), Some(a.get())));
            assert!(
                crate::services::turn_orchestrator::read_channel_queue(
                    &fx.provider,
                    &fx.shared.token_hash,
                    channel_id
                )
                .is_err()
            );
            assert!(path.is_dir());
            assert_eq!(fx.pending(channel_id).unwrap().deferred_rearms, attempt);
        }
        path
    }

    async fn exhaust_actual_failures(
        fx: &Fixture,
        clock: &RecoveryClock,
        channel_id: ChannelId,
        a: MessageId,
        messages: &[MessageId],
        phase2: bool,
    ) -> std::path::PathBuf {
        let path = fail_actual_queue_writes(fx, clock, channel_id, a, messages, phase2, 9).await;
        assert_hold_excluded(fx, channel_id);
        path
    }

    async fn dead_letter_count(pool: &sqlx::PgPool, message_id: MessageId) -> usize {
        let key = message_id.to_string();
        stored_dead_letters(pool)
            .await
            .into_iter()
            .filter(|row| row.3.as_deref() == Some(key.as_str()))
            .count()
    }

    async fn stored_dead_letter(pool: &sqlx::PgPool, message_id: MessageId) -> StoredDeadLetter {
        let key = message_id.to_string();
        stored_dead_letters(pool)
            .await
            .into_iter()
            .find(|row| row.3.as_deref() == Some(key.as_str()))
            .expect("read back the actual TooOld row")
    }

    async fn recovery_pg_fixture(
        label: &str,
    ) -> (
        Fixture,
        crate::db::dispatch_test_db::DispatchPostgresTestDb,
        sqlx::PgPool,
    ) {
        let mut fx = Fixture::new().await;
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_catch_up_hold_ttl",
            label,
        )
        .await;
        let pool = db.connect_and_migrate().await;
        fx.shared = chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        {
            let mut settings = fx.shared.settings.write().await;
            settings.owner_user_id = Some(OWNER_ID);
            settings.allow_all_users = true;
        }
        (fx, db, pool)
    }

    pub(in super::super) async fn assert_hold_ttl_and_cancel_pg(phase2: bool) {
        let (fx, db, pool) = recovery_pg_fixture("exhausted hold TTL and cancellation").await;
        let clock = RecoveryClock::new();
        let channel_id = ChannelId::new(6_813_220 + u64::from(phase2));
        let (a, b) = (clock.message_id(1, 600), clock.message_id(2, 30));
        exhaust_actual_failures(&fx, &clock, channel_id, a, &[b], phase2).await;
        let origin = fx.pending(channel_id).unwrap().armed_at;
        let logs = LogWriter::capture();
        clock.advance(24 * 60 * 60 - 480 - 1);
        let before = api(&fx.shared, channel_id, a, &[b], phase2);
        periodic_sweep(&before, &fx.shared, &fx.provider, &clock).await;
        assert_eq!(*before.outcomes.lock().unwrap(), [(b.get(), false, true)]);
        assert!(before.dead_letters.lock().unwrap().is_empty());
        assert_eq!(dead_letter_count(&pool, b).await, 0);
        assert_eq!(fx.surfaces(channel_id), (Some(a.get()), Some(a.get())));
        assert_eq!(fx.pending(channel_id).unwrap().armed_at, origin);
        assert_hold_excluded(&fx, channel_id);

        clock.advance(1);
        let entered = Arc::new(tokio::sync::Notify::new());
        let mut parked = api(&fx.shared, channel_id, a, &[b], phase2);
        parked.blocked_fetch = Some((usize::from(phase2), Arc::clone(&entered)));
        let mut in_flight = Box::pin(periodic_sweep(&parked, &fx.shared, &fx.provider, &clock));
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                _ = &mut in_flight => panic!("the held scan must park before classifying B"),
                _ = entered.notified() => {}
            }
        })
        .await
        .expect("held scan obtains its fetch lease");
        let held = fx.pending(channel_id).unwrap();
        assert_eq!(held.deferred_rearms, 9);
        assert!(
            fx.shared
                .catch_up_scan_in_progress
                .contains_key(&channel_id)
        );
        let busy = api(&fx.shared, channel_id, a, &[b], phase2);
        let handed_retry = CatchUpRetryState {
            deferred_rearms: 8,
            ..held
        };
        let handed = HashMap::from([(channel_id, handed_retry)]);
        let deps = CatchUpDeps::new(&busy, &fx.shared, &fx.provider).with_clock(&clock);
        run_catch_up_sweep(deps.with_retry_checkpoints(&handed)).await;
        assert_eq!(
            fx.shared
                .catch_up_scan_in_progress
                .get(&channel_id)
                .map(|entry| *entry),
            Some((true, Some(handed_retry))),
            "the busy caller hands its stale retry to the owner"
        );
        assert!(
            busy.strict.fetch_log().is_empty(),
            "a leased channel is skipped in both phases"
        );
        assert!(busy.dead_letters.lock().unwrap().is_empty());
        assert_eq!(fx.surfaces(channel_id), (Some(a.get()), Some(a.get())));
        assert_eq!(
            fx.pending(channel_id),
            Some(held),
            "the busy scan cannot change the owner's hold"
        );
        assert!(
            fx.shared
                .catch_up_scan_in_progress
                .contains_key(&channel_id)
        );
        drop(in_flight);
        assert!(
            !fx.shared
                .catch_up_scan_in_progress
                .contains_key(&channel_id)
        );
        assert_eq!(
            fx.pending(channel_id),
            Some(held),
            "cancellation preserves the hold's cursor and original TTL"
        );
        assert_hold_excluded(&fx, channel_id);
        assert_eq!(fx.pending(channel_id).unwrap().armed_at, origin);
        assert_eq!(dead_letter_count(&pool, b).await, 0);

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let mut first = api(&fx.shared, channel_id, a, &[b], phase2);
        let mut second = api(&fx.shared, channel_id, a, &[b], phase2);
        first.entry_barrier = Some(Arc::clone(&barrier));
        second.entry_barrier = Some(barrier);
        tokio::join!(
            periodic_sweep(&first, &fx.shared, &fx.provider, &clock),
            periodic_sweep(&second, &fx.shared, &fx.provider, &clock),
        );
        assert_eq!(
            first.dead_letters.lock().unwrap().len() + second.dead_letters.lock().unwrap().len(),
            1
        );
        assert_eq!(dead_letter_count(&pool, b).await, 1);
        let row = stored_dead_letter(&pool, b).await;
        assert_eq!(
            row,
            (
                crate::db::relay_dead_letter::KIND_CATCH_UP_TOO_OLD.to_owned(),
                channel_id.to_string(),
                Some(HUMAN_ID.to_string()),
                Some(b.to_string()),
                human(channel_id, b).content,
                "exhausted catch-up hold expired at 24h TTL".to_owned(),
            )
        );
        assert_eq!(fx.surfaces(channel_id), (Some(b.get()), Some(b.get())));
        assert!(fx.pending(channel_id).is_none());
        let kept = chat::mailbox_snapshot(&fx.shared, channel_id).await;
        assert!(kept.v2_queue.is_none(), "an unreadable queue gets no owner");
        assert_eq!(first.accepted(b) + second.accepted(b), 0);

        clock.advance(1);
        let after = api(&fx.shared, channel_id, a, &[b], phase2);
        periodic_sweep(&after, &fx.shared, &fx.provider, &clock).await;
        assert!(after.dead_letters.lock().unwrap().is_empty());
        assert_eq!(dead_letter_count(&pool, b).await, 1);
        assert_eq!(fx.surfaces(channel_id), (Some(b.get()), Some(b.get())));
        assert!(fx.pending(channel_id).is_none());
        let late_drain = api(&fx.shared, channel_id, a, &[b], phase2);
        let late_handed = HashMap::from([(channel_id, handed_retry)]);
        let deps = CatchUpDeps::new(&late_drain, &fx.shared, &fx.provider).with_clock(&clock);
        run_catch_up_sweep(deps.with_retry_checkpoints(&late_handed)).await;
        assert_eq!(
            late_drain.accepted(b),
            0,
            "the late original eighth arm cannot resurrect TTL-retired B"
        );
        assert!(late_drain.dead_letters.lock().unwrap().is_empty());
        assert_eq!(dead_letter_count(&pool, b).await, 1);
        assert_eq!(fx.surfaces(channel_id), (Some(b.get()), Some(b.get())));
        assert!(fx.pending(channel_id).is_none());
        assert!(logs.finish().contains("exhausted hold expired at 24h TTL"));
        pool.close().await;
        db.drop().await;
    }

    pub(in super::super) async fn assert_exhausted_recovery_sender_authorization_pg(phase2: bool) {
        let (fx, db, pool) = recovery_pg_fixture("exhausted hold sender authorization").await;
        let clock = RecoveryClock::new();
        let channel_id = ChannelId::new(6_813_260 + u64::from(phase2));
        let (a, b) = (clock.message_id(1, 600), clock.message_id(2, 30));
        exhaust_actual_failures(&fx, &clock, channel_id, a, &[b], phase2).await;
        {
            let mut settings = fx.shared.settings.write().await;
            settings.allow_all_users = false;
            settings.allowed_user_ids.clear();
        }
        assert!(
            !crate::services::chat::settings::author_authorized(&fx.shared, HUMAN_ID).await,
            "B's sender loses authorization after the nine real persistence failures"
        );
        clock.advance(24 * 60 * 60 - 480);
        for offset in 0..=1 {
            clock.advance(offset);
            let scan = api(&fx.shared, channel_id, a, &[b], phase2);
            periodic_sweep(&scan, &fx.shared, &fx.provider, &clock).await;
            if offset == 0 {
                assert!(
                    scan.strict
                        .fetch_log()
                        .iter()
                        .any(|(_, _, ids)| ids.contains(&b.get())),
                    "the actual TTL sweep reads unauthorized B"
                );
            }
            assert!(scan.outcomes.lock().unwrap().is_empty());
            assert!(scan.dead_letters.lock().unwrap().is_empty());
            assert_eq!(dead_letter_count(&pool, b).await, 0);
            assert_eq!(scan.accepted(b), 0);
            let kept = chat::mailbox_snapshot(&fx.shared, channel_id).await;
            assert!(kept.v2_queue.is_none(), "an unreadable queue gets no owner");
        }
        pool.close().await;
        db.drop().await;
    }

    fn unresolved_dispatch_api(
        shared: &Arc<SharedData>,
        channel_id: ChannelId,
        a: MessageId,
        b: MessageId,
        phase2: bool,
    ) -> RecordingApi {
        let mut strict = StrictApi::new(shared);
        if phase2 {
            strict = strict.with_history(channel_id, vec![own_reply(channel_id, a)]);
        }
        strict = strict.arriving_at(
            usize::from(phase2),
            discord_message(
                channel_id,
                b,
                INFO_BOT_ID,
                true,
                "DISPATCH:6813-unresolved-announce",
            ),
        );
        let mut api = RecordingApi::new(strict);
        api.utility_ids = Some((
            UtilityBotUserIdResolution::Unavailable,
            UtilityBotUserIdResolution::Unconfigured,
        ));
        api
    }

    pub(in super::super) async fn assert_exhausted_recovery_fresh_dispatch_ttl_pg(phase2: bool) {
        let (fx, db, pool) =
            recovery_pg_fixture("exhausted hold does not authorize fresh DISPATCH").await;
        let clock = RecoveryClock::new();
        let channel_id = ChannelId::new(6_813_320 + u64::from(phase2));
        let (a, b) = (clock.message_id(1, 600), clock.message_id(2, 30));
        fx.seed_checkpoint(channel_id, a);
        {
            let mut settings = fx.shared.settings.write().await;
            assert!(!settings.allowed_bot_ids.contains(&INFO_BOT_ID));
            settings.allow_all_users = false;
            settings.allowed_user_ids.clear();
        }
        for attempt in 1..=9 {
            if attempt > 1 {
                clock.advance(60);
            }
            let scan = unresolved_dispatch_api(&fx.shared, channel_id, a, b, phase2);
            periodic_sweep(&scan, &fx.shared, &fx.provider, &clock).await;
            assert!(scan.outcomes.lock().unwrap().is_empty());
            assert_eq!(fx.pending(channel_id).unwrap().deferred_rearms, attempt);
        }
        let hold = fx.pending(channel_id).unwrap();
        clock.advance(24 * 60 * 60 - 480);
        let c = clock.message_id(3, 30);
        let fresh = unresolved_dispatch_api(&fx.shared, channel_id, a, c, phase2);
        periodic_sweep(&fresh, &fx.shared, &fx.provider, &clock).await;
        assert!(
            fresh
                .strict
                .fetch_log()
                .iter()
                .any(|(_, _, ids)| ids.contains(&c.get()))
        );
        assert!(
            fresh.outcomes.lock().unwrap().is_empty(),
            "fresh unresolved C never reaches enqueue"
        );
        assert!(fresh.dead_letters.lock().unwrap().is_empty());
        assert_eq!(dead_letter_count(&pool, c).await, 0);
        assert_eq!(dead_letter_count(&pool, b).await, 0);
        assert_eq!(fx.pending(channel_id), Some(hold));
        assert_eq!(fx.surfaces(channel_id), (Some(a.get()), Some(a.get())));
        assert!(
            crate::services::chat::catch_up::fixtures::queued_items_for_tests(
                &fx.shared, channel_id
            )
            .await
            .is_empty()
        );
        pool.close().await;
        db.drop().await;
    }

    async fn assert_failed_phase1_keeps_hold_without_phase2(binding_unknown: bool) {
        let fx = Fixture::new().await;
        let clock = RecoveryClock::new();
        let channel_id = ChannelId::new(6_813_294 + u64::from(binding_unknown));
        let (a, b) = (clock.message_id(1, 600), clock.message_id(2, 30));
        let path = exhaust_actual_failures(&fx, &clock, channel_id, a, &[b], false).await;
        let hold = fx
            .pending(channel_id)
            .expect("nine actual failures retain B");
        assert_eq!(hold.deferred_rearms, 9);
        assert_eq!(hold.checkpoint, a.get());
        assert!(
            clock.sample().1.duration_since(hold.armed_at) >= Duration::from_secs(480),
            "the failure sequence crosses eight real periodic intervals"
        );
        std::fs::remove_dir(path).expect("C could now be accepted durably if phase 2 ran");
        clock.advance(60);
        let (reply, c) = (clock.message_id(3, 20), clock.message_id(4, 10));
        assert!(a < b && b < reply && reply < c);
        let mut scan = RecordingApi::new(StrictApi::new(&fx.shared).with_history(
            channel_id,
            vec![
                human(channel_id, b),
                own_reply(channel_id, reply),
                human(channel_id, c),
            ],
        ));
        if binding_unknown {
            scan.first_binding_unknown
                .store(true, std::sync::atomic::Ordering::SeqCst);
        } else {
            scan.fail_after_cursor = Some(a.get());
        }
        periodic_sweep(&scan, &fx.shared, &fx.provider, &clock).await;
        assert_eq!(
            *scan.failed_fetches.lock().unwrap(),
            if binding_unknown {
                vec![]
            } else {
                vec![after(a)]
            },
            "the fetch-error case actually attempts the held cursor"
        );
        assert!(
            scan.strict.fetch_log().is_empty(),
            "phase 2 performs zero actual recent fetches after the held gap was unread"
        );
        assert!(scan.outcomes.lock().unwrap().is_empty());
        assert_eq!(scan.accepted(c), 0);
        assert!(scan.dead_letters.lock().unwrap().is_empty());
        assert_eq!(
            fx.pending(channel_id),
            Some(hold),
            "hold origin and budgets remain exact"
        );
        assert_eq!(fx.surfaces(channel_id), (Some(a.get()), Some(a.get())));
        assert!(
            crate::services::chat::catch_up::fixtures::queued_items_for_tests(
                &fx.shared, channel_id
            )
            .await
            .is_empty()
        );
        assert_hold_excluded(&fx, channel_id);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn exhausted_recovery_failed_phase1_fetch_preserves_unread_hold_gap() {
        assert_failed_phase1_keeps_hold_without_phase2(false).await;
        assert_failed_phase1_keeps_hold_without_phase2(true).await;
    }
}
