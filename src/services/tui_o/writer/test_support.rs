#![cfg(unix)]

use std::collections::VecDeque;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::actor::{POLL_INTERVAL, run_channel};
use super::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingEvidence, BindingLog, BindingRecord,
    BindingTarget,
};
use super::confirm;
use super::deliver::{ChannelWriter, Step};
use super::pieces::{self, Derived, PieceWork, UnitDeriver};
use super::rotation::Sources;
use super::*;
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{PieceOutcome, SettledCoord};
use crate::services::tui_o::store::{ChannelStore, InitSource, Initialized, OStore, StoreConfig};
use crate::services::tui_prompt_dedupe::binding_events::SourceId;

pub mod transition;

pub const BOT: u64 = 42;
pub const CHANNEL: u64 = 7;

#[derive(Clone, Copy)]
pub enum Reply {
    Created,
    CreatedUnseen,
    Unsent,
    Refused(u16),
    NotSent,
    Transformed,
    CreatedByOther,
    CreatedBehind,
    CreatedReordered,
}

type PostHook = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;

#[derive(Default)]
pub struct FakePort {
    usage_footer_pool: OnceLock<sqlx::PgPool>,
    settlement_look_delays: OnceLock<(Duration, Duration)>,
    pub history: Arc<Mutex<Vec<SeenMessage>>>,
    pub(super) edits: Arc<Mutex<Vec<(u64, String)>>>,
    pub(super) edit_refusal: Mutex<Option<u16>>,
    pub replies: Mutex<VecDeque<Reply>>,
    pub(super) posts: Mutex<Vec<String>>,
    pub(super) prepared_before_post: Mutex<Vec<bool>>,
    pub ledger: Mutex<Option<PathBuf>>,
    pub unreadable: AtomicBool,
    pub lazy: AtomicBool,
    pub started: Arc<Mutex<Vec<&'static str>>>,
    pub hold: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    pub on_post: PostHook,
    pub history_reads: AtomicUsize,
    pub(super) message_reads: AtomicUsize,
    pub on_construct: Mutex<Option<Box<dyn Fn() + Send>>>,
    pub delay: Mutex<Option<std::time::Duration>>,
    pub(super) enforced_nonces: OnceLock<Mutex<Vec<Option<String>>>>,
    pub reply_to: Mutex<Vec<Option<u64>>>,
    pub(crate) joined: Mutex<Vec<u64>>,
    pub(super) attachments: Mutex<Vec<(String, Vec<u8>)>>,
}

impl FakePort {
    pub fn use_fast_settlement(&self) {
        self.settlement_look_delays
            .set((Duration::from_millis(10), Duration::from_millis(30)))
            .unwrap();
    }

    pub fn say(&self, author_id: u64, content: &str) -> SeenMessage {
        let mut history = self.history.lock().unwrap();
        let id = 1000 + history.len() as u64;
        let content = content.to_string();
        let message = SeenMessage {
            id,
            author_id,
            content,
        };
        history.push(message.clone());
        message
    }

    pub fn posts(&self) -> Vec<String> {
        self.posts.lock().unwrap().clone()
    }

    pub fn edits(&self) -> Vec<(u64, String)> {
        self.edits.lock().unwrap().clone()
    }
}

impl DiscordPort for FakePort {
    fn edit_tool_card(
        &self,
        _: u64,
        id: u64,
        content: String,
        _: String,
        _: Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let history = Arc::clone(&self.history);
        let edits = Arc::clone(&self.edits);
        let refusal = *self.edit_refusal.lock().unwrap();
        async move {
            if let Some(status) = refusal {
                return PostOutcome::Refused(status);
            }
            let mut history = history.lock().unwrap();
            let Some(message) = history.iter_mut().find(|message| message.id == id) else {
                return PostOutcome::Refused(404);
            };
            message.content.clone_from(&content);
            edits.lock().unwrap().push((id, content));
            PostOutcome::Created(message.clone())
        }
    }

    fn settlement_look_delays(&self) -> (Duration, Duration) {
        self.settlement_look_delays
            .get()
            .copied()
            .unwrap_or((confirm::FIRST_LOOK, confirm::LAST_LOOK))
    }

    fn usage_footer_pool(&self) -> Option<&sqlx::PgPool> {
        self.usage_footer_pool.get()
    }

    fn enforces_nonce(&self) -> bool {
        self.enforced_nonces.get().is_some()
    }

    fn post_origin_reply(
        &self,
        channel: u64,
        content: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
        reply_to: Option<u64>,
        nonce: Option<String>,
        _: (bool, Option<&'static str>, Option<u64>),
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        if let Some(sent) = self.enforced_nonces.get() {
            sent.lock().unwrap().push(nonce);
        }
        self.reply_to.lock().unwrap().push(reply_to);
        self.post_origin(channel, content, origin)
    }

    fn mark_joined(
        &self,
        _channel: u64,
        message: u64,
    ) -> impl Future<Output = ()> + Send + 'static {
        self.joined.lock().unwrap().push(message);
        std::future::ready(())
    }

    fn bot_id(&self) -> u64 {
        BOT
    }

    fn post_unit_attachment(
        &self,
        channel: u64,
        caption: String,
        _: Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
        reply_to: Option<u64>,
        bytes: Vec<u8>,
        filename: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        self.reply_to.lock().unwrap().push(reply_to);
        self.attachments.lock().unwrap().push((filename, bytes));
        self.post(channel, caption)
    }

    fn post(
        &self,
        _channel: u64,
        content: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        if let Some(hook) = self.on_construct.lock().unwrap().as_ref() {
            hook();
        }
        let ledger = self
            .ledger
            .lock()
            .unwrap()
            .clone()
            .map(std::fs::read_to_string);
        let prepared = ledger
            .and_then(Result::ok)
            .is_some_and(|text| text.contains(&format!("\"payload\":{content:?}")));
        self.prepared_before_post.lock().unwrap().push(prepared);
        self.posts.lock().unwrap().push(content.clone());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Reply::Created);
        let outcome = match reply {
            Reply::Created => PostOutcome::Created(self.say(BOT, &content)),
            Reply::CreatedUnseen => {
                self.say(BOT, &content);
                PostOutcome::Uncertain("response lost".into())
            }
            Reply::Unsent => PostOutcome::Uncertain("connection reset".into()),
            Reply::Refused(status) => PostOutcome::Refused(status),
            Reply::NotSent => PostOutcome::NotSent("postgres unavailable".into(), None),
            Reply::Transformed => PostOutcome::Created(self.say(BOT, &content.to_uppercase())),
            Reply::CreatedByOther => PostOutcome::Created(self.say(BOT + 1, &content)),
            Reply::CreatedBehind => PostOutcome::Created(SeenMessage {
                id: 50,
                author_id: BOT,
                content,
            }),
            Reply::CreatedReordered => {
                let id = self.say(BOT, &content).id - 2;
                PostOutcome::Created(SeenMessage {
                    id,
                    author_id: BOT,
                    content,
                })
            }
        };
        let on_post = Arc::clone(&self.on_post);
        let lazy = self.lazy.load(Ordering::SeqCst).then(|| {
            let hold = self.hold.lock().unwrap().take();
            (Arc::clone(&self.started), hold)
        });
        let delay = *self.delay.lock().unwrap();
        async move {
            if let Some(hook) = on_post.lock().unwrap().as_ref() {
                hook();
            }
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            if let Some((started, hold)) = lazy {
                started.lock().unwrap().push("http");
                if let Some(hold) = hold {
                    let _ = hold.await;
                }
            }
            outcome
        }
    }

    fn history_after(
        &self,
        _channel: u64,
        after: u64,
    ) -> impl Future<Output = Result<Vec<SeenMessage>, String>> + Send {
        self.history_reads.fetch_add(1, Ordering::SeqCst);
        let readable = !self.unreadable.load(Ordering::SeqCst);
        let history = self.history.lock().unwrap();
        let page: Vec<SeenMessage> = history
            .iter()
            .filter(|m| readable && m.id > after)
            .take(confirm::HISTORY_PAGE)
            .cloned()
            .collect();
        async move { Ok(page) }
    }

    fn message(
        &self,
        _channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<SeenMessage>, String>> + Send {
        self.message_reads.fetch_add(1, Ordering::SeqCst);
        let found = match self.unreadable.load(Ordering::SeqCst) {
            true => Err("HTTP 403 Forbidden".to_owned()),
            false => Ok(self
                .history
                .lock()
                .unwrap()
                .iter()
                .find(|m| m.id == id)
                .cloned()),
        };
        async move { found }
    }
}

#[derive(Default)]
pub struct FakeLease {
    pub busy: AtomicBool,
    pub released: Arc<AtomicUsize>,
    pub on_acquire: Mutex<Option<Box<dyn Fn() + Send>>>,
    pub unavailable: Mutex<Vec<u64>>,
}

pub struct Held(Arc<AtomicUsize>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl DeliveryLease for Arc<FakeLease> {
    type Held = Held;

    fn try_acquire(&self, _channel: u64, _serial: u64) -> Option<Held> {
        if let Some(hook) = self.on_acquire.lock().unwrap().as_ref() {
            hook();
        }
        (!self.busy.load(Ordering::SeqCst)).then(|| Held(Arc::clone(&self.released)))
    }

    fn writer_unavailable(&self, channel: u64) {
        self.unavailable.lock().unwrap().push(channel);
    }
}

#[derive(Clone)]
pub struct Alarms {
    channel: u64,
    pub raised: Arc<Mutex<Vec<WriterAlarm>>>,
    pub cleared: Arc<AtomicUsize>,
    pub(super) readers: Arc<Mutex<Option<usize>>>,
}

impl AlarmSink for Alarms {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        assert_eq!(channel, self.channel);
        self.raised.lock().unwrap().push(alarm);
    }

    fn waiting_cleared(&self, channel: u64) {
        assert_eq!(channel, self.channel);
        self.cleared.fetch_add(1, Ordering::SeqCst);
    }

    fn reconcile_reader_count(&self, channel: u64, count: usize) {
        assert_eq!(channel, self.channel);
        *self.readers.lock().unwrap() = Some(count);
    }
}

impl Alarms {
    pub fn taken(&self) -> Vec<WriterAlarm> {
        std::mem::take(&mut self.raised.lock().unwrap())
    }

    pub(super) fn readers(&self) -> Option<usize> {
        *self.readers.lock().unwrap()
    }
}

pub type Writer = ChannelWriter<FakePort, Arc<FakeLease>, Alarms>;

pub struct Harness {
    pub channel_id: u64,
    pub _runtime: tempfile::TempDir,
    pub store: OStore,
    pub gate: Arc<OwnershipGate>,
    pub port: Arc<FakePort>,
    pub lease: Arc<FakeLease>,
    pub alarms: Alarms,
}

impl Default for Harness {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness {
    pub fn new() -> Self {
        Self::build(|_| Vec::new())
    }

    pub fn build(sources: impl FnOnce(&std::path::Path) -> Vec<InitSource>) -> Self {
        Self::build_channel(CHANNEL, sources)
    }

    pub fn build_channel(
        channel_id: u64,
        sources: impl FnOnce(&std::path::Path) -> Vec<InitSource>,
    ) -> Self {
        Self::before_adoption(channel_id).initialize(sources)
    }

    pub fn initialize(self, sources: impl FnOnce(&std::path::Path) -> Vec<InitSource>) -> Self {
        self.initialize_for_parent(None, sources)
    }

    pub(super) fn initialize_for_parent(
        self,
        child: Option<(u64, crate::services::agent_protocol::RuntimeHandoffKind)>,
        sources: impl FnOnce(&std::path::Path) -> Vec<InitSource>,
    ) -> Self {
        let sources = sources(self._runtime.path());
        let init = |channel| {
            let (initial_anchor, build_digest, at) = (100, "b".to_string(), Utc::now());
            Ok(Initialized {
                initial_binding_seq: None,
                policy_parent: child.map(|(parent, _)| parent),
                channel,
                sources: sources.clone(),
                initial_anchor,
                build_digest,
                at,
            })
        };
        if let Some((parent, kind)) = child {
            use crate::services::session_host::surface_policy::{InitScope, VerifiedSurface};
            use crate::services::tui_o::store::InitOrigin;
            let thread =
                crate::domain::channel::ChannelInfo::thread_for_test(self.channel_id, parent);
            let verified = VerifiedSurface::from_discord_for_test(&thread, kind).unwrap();
            let scope = InitScope::from_boot(&[parent].into(), &[(parent, kind)].into());
            self.store
                .begin_era_as_for_test(
                    &init(self.channel_id).unwrap(),
                    InitOrigin::Fresh,
                    &scope,
                    Some(&verified),
                )
                .unwrap();
        } else {
            self.store
                .begin_fixture_era(&[self.channel_id], Utc::now(), init)
                .unwrap();
        }
        self
    }

    pub fn before_adoption(channel_id: u64) -> Self {
        let runtime = tempfile::tempdir().unwrap();
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, runtime.path())
            .unwrap()
            .unwrap();
        let harness = Self {
            channel_id,
            _runtime: runtime,
            store,
            gate: Arc::default(),
            port: Arc::default(),
            lease: Arc::default(),
            alarms: Alarms {
                channel: channel_id,
                raised: Arc::default(),
                cleared: Arc::default(),
                readers: Arc::default(),
            },
        };
        *harness.port.ledger.lock().unwrap() = Some(ledger_path(&harness));
        harness
    }

    pub fn channel(&self) -> ChannelStore {
        let era = self.store.read_era().unwrap().unwrap();
        self.store
            .open_channel(&era, self.channel_id)
            .unwrap()
            .unwrap()
    }

    pub fn recovered_spool_records(&self) -> u64 {
        self.channel().recovery_costs().spool_records
    }

    pub fn recover_boot_segments(&self, provider: ShadowProvider) -> RecoverySegmentCounts {
        boot::capture();
        let recovery = self.channel().recovery_costs();
        boot::Trace::new(self.channel_id, Some(provider), 0, 0)
            .phase("recover")
            .finish_recover("ok", Some(recovery));
        let recovery = boot::events()
            .into_iter()
            .find(|event| event.stage == "recover" && event.status == "ok")
            .unwrap()
            .details
            .recovery
            .unwrap();
        RecoverySegmentCounts {
            verified: recovery.segments.verified,
            scanned: recovery.segments.scanned,
            no_proof_sources: recovery.segments.no_proof_sources,
            ineligible_proof_sources: recovery.segments.ineligible_proof_sources,
            manifest_mismatch_sources: recovery.segments.manifest_mismatch_sources,
            uncovered_sources: recovery.segments.uncovered_sources,
            ledger_blocked_sources: recovery.segments.ledger_blocked_sources,
            spool_records: recovery.spool_records,
        }
    }

    pub fn writer(&self) -> Writer {
        writer_over(self, self.channel())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoverySegmentCounts {
    pub verified: u64,
    pub scanned: u64,
    pub no_proof_sources: u64,
    pub ineligible_proof_sources: u64,
    pub manifest_mismatch_sources: u64,
    pub uncovered_sources: u64,
    pub ledger_blocked_sources: u64,
    pub spool_records: u64,
}

pub fn settled_coord_for_test(source: SourceId, range: std::ops::Range<u64>) -> SettledCoord {
    SettledCoord::new(source, range)
}

pub fn certify_settled_coord_for_test(
    store: &mut ChannelStore,
    coord: &mut SettledCoord,
    scope: (u64, u64, u8),
    holes: &[std::ops::Range<u64>],
) -> usize {
    store.certify_settlement(coord, scope, holes).unwrap();
    coord.replay.as_ref().unwrap().open_holes.len()
}

pub fn derive_scoped_output(
    deriver: &mut UnitDeriver,
    source: &SourceId,
    record: &CapturedRecord,
) -> Vec<Derived> {
    deriver.derive_scoped(
        record,
        source,
        crate::services::tui_o::shadow::IDENTITY_VERSION,
        Err("input notice candidate absent".into()),
        || None,
    )
}

pub fn unit(native_key: &str) -> UnitKey {
    let (provider, kind) = (ShadowProvider::Claude, UnitKind::Body);
    UnitKey {
        channel_id: CHANNEL,
        provider,
        native_key: native_key.into(),
        kind,
    }
}

pub fn codex_summary_deriver(
    channel: u64,
    inputs: pieces::SummaryInputs,
    profile: fn(&Path) -> Option<String>,
    is_subscription: fn(&str) -> bool,
) -> UnitDeriver {
    UnitDeriver::new(channel, ShadowProvider::Codex)
        .with_turn_summary(inputs)
        .with_codex_quota_profile(profile, is_subscription)
}

pub fn piece(native_key: &str, payload: &str) -> Derived {
    Derived::Piece(PieceWork {
        tool_card_members: Vec::new(),
        unit_key: unit(native_key),
        index: 0,
        payload: payload.into(),
        summary: None,
        notice_origin: None,
        reply: None,
    })
}

pub fn outcome(writer: &mut Writer, native_key: &str) -> Option<PieceOutcome> {
    let ledger = writer.store().ledger();
    ledger
        .latest_piece(&unit(native_key), 0)
        .and_then(|(_, piece)| piece.outcome.clone())
}

pub fn ledger_path(harness: &Harness) -> PathBuf {
    harness
        ._runtime
        .path()
        .join("o_store")
        .join(harness.channel_id.to_string())
        .join("ledger.jsonl")
}

pub fn age_ledger_past_resend_wait(harness: &Harness) {
    let path = ledger_path(harness);
    let earlier =
        Utc::now() - chrono::Duration::from_std(super::local_retry::LOCAL_RETRY_DELAY).unwrap();
    let aged: String = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut line: serde_json::Value = serde_json::from_str(line).unwrap();
            line["at"] = serde_json::to_value(earlier).unwrap();
            format!("{line}\n")
        })
        .collect();
    std::fs::write(&path, aged).unwrap();
}

pub fn row(id: &str, text: &str) -> Vec<u8> {
    let row = serde_json::json!({
        "type": "assistant", "uuid": format!("u-{id}"), "apiBlockIndex": 0,
        "message": {"id": id, "content": [{"type": "text", "text": text}]},
    });
    let mut line = serde_json::to_vec(&row).unwrap();
    line.push(b'\n');
    line
}
pub fn append(path: &Path, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
}
pub fn switched_over(body: &[u8]) -> (Harness, PathBuf, SourceId) {
    switched_over_on(CHANNEL, body)
}
pub fn switched_over_on(channel: u64, body: &[u8]) -> (Harness, PathBuf, SourceId) {
    switched_over_with_session(channel, "s1", body)
}

pub(super) fn switched_over_with_session(
    channel: u64,
    session: &str,
    body: &[u8],
) -> (Harness, PathBuf, SourceId) {
    let harness = Harness::before_adoption(channel);
    let path = harness._runtime.path().join("t.jsonl");
    std::fs::write(&path, body).unwrap();
    let source = source_id_for(session, &path).unwrap();
    let harness = harness.initialize(|_| {
        vec![InitSource {
            source_id: source.clone(),
            delivery_start: body.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(body)),
        }]
    });
    (harness, path, source)
}
pub async fn polls(count: u32) {
    tokio::time::sleep(POLL_INTERVAL * count).await;
}
pub type Actor = tokio::task::JoinHandle<Option<super::deliver::StopCause>>;
pub fn spawn(writer: Writer) -> (watch::Sender<bool>, Actor) {
    spawn_as(writer, ShadowProvider::Claude)
}
pub fn spawn_as(mut writer: Writer, provider: ShadowProvider) -> (watch::Sender<bool>, Actor) {
    let bindings = startup_log(&mut writer);
    spawn_with(writer, provider, bindings)
}
pub fn spawn_with(
    writer: Writer,
    provider: ShadowProvider,
    bindings: Arc<impl BindingEvents>,
) -> (watch::Sender<bool>, Actor) {
    let (stop, stopped) = watch::channel(false);
    let resumed = watch::channel(false).0;
    let task = tokio::spawn(run_channel(writer, provider, bindings, stopped, resumed));
    (stop, task)
}
pub fn event(seq: u64, record: BindingRecord, committed_at: DateTime<Utc>) -> BindingEvent {
    BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        tmux_session: "tmux".into(),
        execution_nonce: "nonce".into(),
        record,
        committed_at,
    }
}
pub fn bound(
    seq: u64,
    old: Option<&SourceId>,
    new: BindingTarget,
    cause: BindingCause,
    parent_hint: Option<&SourceId>,
) -> BindingEvent {
    let evidence = BindingEvidence {
        hook_event: HookEventKind::SessionStart.as_str().into(),
        received_at: Utc::now(),
        reclaims: false,
    };
    let record = BindingRecord::Bound {
        old: old.cloned(),
        new,
        cause,
        parent_hint: parent_hint.cloned(),
        evidence,
    };
    event(seq, record, Utc::now())
}
pub fn append_restart_end(
    harness: &Harness,
    path: &Path,
    binding: &BindingEvent,
    failure: Option<crate::services::tui_o::store::restart_end::TurnFailure>,
) {
    use super::input_facts::InputFacts;
    use crate::services::tui_o::shadow::SourceBinding;
    use crate::services::tui_o::store::restart_end::{self, RestartEnd};

    let source = harness.channel().cursors().next().unwrap().source.clone();
    let bytes = std::fs::read(path).unwrap();
    let mut facts = InputFacts::open(SourceBinding {
        channel_id: binding.channel_id,
        provider: ShadowProvider::Claude,
        source: source.clone(),
    })
    .unwrap();
    facts.read_through(bytes.len() as u64).unwrap();
    let (open_after, native_turn_id) = facts.open_window().unwrap();
    let cutoff = if failure.is_some() {
        open_after
    } else {
        bytes.len() as u64
    };
    restart_end::append(
        harness._runtime.path(),
        &RestartEnd {
            end_id: "ended-turn".into(),
            channel: binding.channel_id,
            provider: ShadowProvider::Claude,
            source,
            tmux_session: binding.tmux_session.clone(),
            execution_nonce: binding.execution_nonce.clone(),
            binding_seq: binding.seq,
            cutoff,
            prefix_hash: hex::encode(Sha256::digest(&bytes[..cutoff as usize])),
            open_after,
            native_turn_id,
            failure,
        },
    )
    .unwrap();
}
pub fn startup_log(writer: &mut Writer) -> Arc<FakeBindings> {
    let bindings = Arc::new(FakeBindings::new());
    let sources: Vec<SourceId> = writer.store().cursors().map(|c| c.source.clone()).collect();
    for (seq, source) in (1..).zip(sources) {
        let target = BindingTarget::Source(source);
        bindings.commit(bound(seq, None, target, BindingCause::Startup, None));
    }
    bindings
}
pub struct FakeBindings {
    pub events: Mutex<Vec<BindingEvent>>,
    pub(super) notice: watch::Sender<u64>,
    pub(super) failing: Mutex<Option<String>>,
}
impl Default for FakeBindings {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeBindings {
    pub fn new() -> Self {
        let (events, notice) = (Mutex::new(Vec::new()), watch::channel(0).0);
        let failing = Mutex::new(None);
        Self {
            events,
            notice,
            failing,
        }
    }
    pub fn fail(&self, error: Option<&str>) {
        *self.failing.lock().unwrap() = error.map(str::to_string);
    }
    pub fn commit(&self, event: BindingEvent) {
        let seq = event.seq;
        self.events.lock().unwrap().push(event);
        self.notice.send_replace(seq);
    }
}

impl BindingEvents for FakeBindings {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        if let Some(error) = self.failing.lock().unwrap().clone() {
            return Err(error);
        }
        let events = self.events.lock().unwrap();
        let mine = events
            .iter()
            .filter(|e| e.channel_id == channel && e.seq > after);
        Ok(mine.cloned().collect())
    }

    fn subscribe(&self, _channel: u64) -> watch::Receiver<u64> {
        self.notice.subscribe()
    }
}

pub fn writer_over(harness: &Harness, store: ChannelStore) -> Writer {
    let (gate, port) = (Arc::clone(&harness.gate), Arc::clone(&harness.port));
    let lease = Arc::clone(&harness.lease);
    ChannelWriter::new(store, gate, port, lease, harness.alarms.clone())
}

pub async fn halt(stop: watch::Sender<bool>, task: Actor) {
    stop.send(true).unwrap();
    task.await.unwrap();
}

pub struct ODrive {
    harness: Harness,
    writer: Writer,
    sources: Sources<BindingLog>,
    deriver: UnitDeriver,
    owed: VecDeque<Derived>,
}

impl Default for ODrive {
    fn default() -> Self {
        Self::new()
    }
}

impl ODrive {
    pub fn root(&self) -> &std::path::Path {
        self.harness._runtime.path()
    }

    pub fn store(&self) -> &OStore {
        &self.harness.store
    }

    pub fn new() -> Self {
        let harness = Harness::new();
        harness.channel().set_binding_checkpoint(0).unwrap();
        harness.gate.acquired();
        let mut drive = Self {
            writer: harness.writer(),
            sources: Sources::new(CHANNEL, ShadowProvider::Codex, Arc::new(BindingLog)),
            deriver: UnitDeriver::new(CHANNEL, ShadowProvider::Codex),
            owed: VecDeque::new(),
            harness,
        };
        let resumed = drive
            .sources
            .resume(&mut drive.writer, &mut drive.deriver, &mut drive.owed);
        resumed.unwrap();
        drive
    }

    pub async fn step(&mut self) -> Vec<String> {
        self.sources.follow(&mut self.writer).unwrap();
        let (writer, deriver, owed) = (&mut self.writer, &mut self.deriver, &mut self.owed);
        self.sources.capture(writer, deriver, owed).unwrap();
        while let Some(item) = self.owed.pop_front() {
            assert_eq!(self.writer.deliver(&item).await, Step::Done);
        }
        self.harness.port.posts()
    }

    pub fn restart(&mut self) {
        self.writer = self.harness.writer();
        self.sources = Sources::new(CHANNEL, ShadowProvider::Codex, Arc::new(BindingLog));
        self.deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        self.owed.clear();
        let (writer, deriver, owed) = (&mut self.writer, &mut self.deriver, &mut self.owed);
        self.sources.resume(writer, deriver, owed).unwrap();
    }

    pub fn captured_through(&mut self, source: &SourceId) -> Option<u64> {
        let cursor = self.writer.store().cursor(source);
        cursor.map(|cursor| cursor.captured_through)
    }
}

pub(super) fn captured(value: serde_json::Value) -> CapturedRecord {
    let line = serde_json::to_vec(&value).unwrap();
    CapturedRecord {
        start: 0,
        end: line.len() as u64 + 1,
        line,
    }
}

pub(super) fn timestamp(second: u8) -> String {
    format!("2026-10-19T00:00:{second:02}Z")
}

pub(super) fn prompt(id: &str, second: u8) -> CapturedRecord {
    captured(serde_json::json!({
        "type":"user", "uuid":format!("prompt-{id}"), "timestamp":timestamp(second),
        "message":{"content":"request"},
    }))
}

pub(super) fn body(id: &str, second: u8) -> CapturedRecord {
    captured(serde_json::json!({
        "type":"assistant", "uuid":format!("uuid-{id}"), "apiBlockIndex":0,
        "timestamp":timestamp(second), "message":{"id":id, "usage":{"input_tokens":100},
            "content":[{"type":"text", "text":format!("answer {id}")}]},
    }))
}

pub(super) fn idle(second: u8) -> CapturedRecord {
    captured(serde_json::json!({
        "type":"system", "subtype":"stop_hook_summary", "timestamp":timestamp(second),
    }))
}

pub(super) fn records(id: &str, second: u8) -> [CapturedRecord; 3] {
    [prompt(id, second), body(id, second + 1), idle(second + 10)]
}

pub(super) async fn deliver_all(writer: &mut Writer, items: &[Derived]) {
    for item in items {
        assert_eq!(writer.deliver(item).await, Step::Done, "{item:?}");
    }
}

pub struct FooterWriter {
    harness: Harness,
    writer: Writer,
}

impl FooterWriter {
    pub fn new(channel: u64, pool: sqlx::PgPool) -> Self {
        let harness = Harness::build_channel(channel, |_| Vec::new());
        harness.gate.acquired();
        harness.port.usage_footer_pool.set(pool).unwrap();
        let writer = harness.writer();
        Self { harness, writer }
    }

    pub fn root(&self) -> &std::path::Path {
        self.harness._runtime.path()
    }

    pub fn restart(&mut self) {
        self.writer = self.harness.writer();
    }

    pub async fn turn(&mut self, id: &str) -> String {
        use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};

        let session = uuid::Uuid::new_v4().to_string();
        let now = Utc::now();
        let root = record_dir();
        std::fs::create_dir_all(&root).unwrap();
        let path = record_path(&root, &session);
        std::fs::write(
            &path,
            serde_json::json!({"session_id":session, "rate_limits":{
                "five_hour":{"used_percentage":24,"resets_at": now.timestamp()+18000}
            }})
            .to_string(),
        )
        .unwrap();
        let ledger = self.writer.store().ledger();
        let mut derive = UnitDeriver::new(self.harness.channel_id, ShadowProvider::Claude)
            .with_turn_summary(pieces::SummaryInputs {
                turn_marks: ledger.summary_turn_marks(),
                disposed: ledger.summary_disposed_unit_hashes(),
                context_window: None,
            });
        let [prompt, body, terminal] = records(id, 0).map(|record| {
            let mut value: serde_json::Value = serde_json::from_slice(&record.line).unwrap();
            value["sessionId"] = serde_json::json!(session);
            captured(value)
        });
        let before = self.harness.port.posts().len();
        for record in [prompt, body, terminal] {
            deliver_all(&mut self.writer, &derive.derive(&record)).await;
        }
        let posts = self.harness.port.posts();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(posts.len(), before + 2, "{posts:?}");
        assert_eq!(posts[before], format!("answer {id}"));
        posts[before + 1].clone()
    }
}
