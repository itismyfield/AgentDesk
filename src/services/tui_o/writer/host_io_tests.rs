use super::*;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget, ChannelBindingLog,
};
use crate::services::tui_o::writer::{PostOutcome, SeenMessage};

pub type DeliveryWriterGuard = Box<dyn Send + Sync>;

pub async fn ready_delivery_writer(
    pool: &sqlx::PgPool,
    row: &crate::db::intake_outbox::IntakeOutboxRow,
) -> DeliveryWriterGuard {
    use crate::services::tui_o::ownership::execution;

    let channel = row.channel_id.parse().unwrap();
    let permit = execution::read(pool, &row.provider, channel, &row.target_instance_id)
        .await
        .unwrap()
        .expect("promoted delivery has an execution owner");
    assert_eq!(Some(permit.generation), row.owner_generation);
    let boot = cutover::boot_snapshot().unwrap();
    boot.observe_for(&row.provider, channel, Ok(Some(permit)));
    let provider = crate::domain::provider::ProviderKind::from_str(&row.provider).unwrap();
    if crate::services::session_host::surface_policy::uses_relay(&provider, channel) {
        return Box::new(());
    }
    let gate = boot
        .execution_for(channel, &row.provider)
        .unwrap()
        .permit
        .unwrap()
        .gate();
    let readiness = process_readiness();
    let claim = readiness.claim_kind_for_test(
        channel,
        cutover::intake_route::provider_kind(&row.provider).unwrap(),
    );
    let stopping = locked(&readiness.hosted)[&channel].stop.1.clone();
    let (resumed_tx, resumed) = watch::channel(true);
    let owed = OwedView {
        published: watch::channel(None).1,
        demand: Demand::default(),
    };
    let watched = (resumed, owed, stopping);
    readiness.track(channel, gate, watched);
    readiness.set(channel, true);
    Box::new((claim, resumed_tx))
}

#[derive(Default)]
pub struct BindingLogHost {
    pub posts: Arc<Posts>,
    pub alarms: Alarms,
}

impl HostIo for BindingLogHost {
    type Port = Posts;
    type Lease = AnyLease;
    type Alarms = Alarms;
    type Bindings = ChannelBindingLog;

    fn port(&self) -> impl Future<Output = Arc<Posts>> + Send {
        std::future::ready(Arc::clone(&self.posts))
    }

    fn lease(&self) -> AnyLease {
        AnyLease
    }

    fn alarms(&self) -> Alarms {
        self.alarms.clone()
    }

    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
        Arc::new(ChannelBindingLog::new(channel, provider))
    }

    fn activation_facts(
        &self,
        _: u64,
        _: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
        std::future::ready(Ok(Default::default()))
    }

    fn intake_busy(&self, _: u64) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }
}

#[derive(Default)]
pub struct Posts {
    records: Mutex<Vec<(u64, SeenMessage)>>,
    lost: Mutex<std::collections::VecDeque<bool>>,
    missing: Mutex<Vec<u64>>,
    replies: Mutex<Vec<(u64, String, Option<u64>)>>,
}

impl Posts {
    pub fn replies(&self, channel: u64) -> Vec<(String, Option<u64>)> {
        let replies = locked(&self.replies);
        let to = replies.iter().filter(|(c, ..)| *c == channel);
        to.map(|(_, content, reply)| (content.clone(), *reply))
            .collect()
    }

    pub fn to(&self, channel: u64) -> Vec<String> {
        let posts = locked(&self.records);
        let to = posts.iter().filter(|(c, _)| *c == channel);
        to.map(|(_, message)| message.content.clone()).collect()
    }
}

impl DiscordPort for Posts {
    fn bot_id(&self) -> u64 {
        42
    }

    fn post(
        &self,
        channel: u64,
        content: String,
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        let mut posts = locked(&self.records);
        let id = 101 + posts.len() as u64;
        let author_id = 42;
        let receipt = SeenMessage {
            id,
            author_id,
            content,
        };
        posts.push((channel, receipt.clone()));
        if locked(&self.lost).pop_front().unwrap_or(false) {
            locked(&self.missing).push(id);
            return std::future::ready(PostOutcome::Uncertain("response lost".into()));
        }
        std::future::ready(PostOutcome::Created(receipt))
    }

    fn post_origin_reply(
        &self,
        channel: u64,
        content: String,
        origin: Option<
            crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
        >,
        reply_to: Option<u64>,
        _nonce: Option<String>,
        _: (bool, Option<&'static str>, Option<u64>),
    ) -> impl Future<Output = PostOutcome> + Send + 'static {
        locked(&self.replies).push((channel, content.clone(), reply_to));
        self.post_origin(channel, content, origin)
    }

    fn history_after(
        &self,
        channel: u64,
        after: u64,
    ) -> impl Future<Output = Result<Vec<SeenMessage>, String>> + Send {
        let posts = locked(&self.records);
        let missing = locked(&self.missing);
        let page = posts
            .iter()
            .filter(|(c, m)| *c == channel && m.id > after && !missing.contains(&m.id));
        let mut page: Vec<_> = page.map(|(_, m)| m.clone()).collect();
        if !missing.is_empty() && after < 500_000 {
            page.push(SeenMessage {
                id: 500_000,
                author_id: 77,
                content: "readable".into(),
            });
        }
        std::future::ready(Ok(page))
    }

    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<SeenMessage>, String>> + Send {
        let posts = locked(&self.records);
        let missing = locked(&self.missing);
        let found = posts
            .iter()
            .find(|(c, m)| *c == channel && m.id == id && !missing.contains(&m.id));
        std::future::ready(Ok(found.map(|(_, m)| m.clone())))
    }
}

pub struct AnyLease;

impl DeliveryLease for AnyLease {
    type Held = ();
    fn try_acquire(&self, _: u64, _: u64) -> Option<()> {
        Some(())
    }
}

#[derive(Clone, Default)]
pub struct Alarms(pub Arc<Mutex<Vec<(u64, WriterAlarm)>>>);

impl AlarmSink for Alarms {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        locked(&self.0).push((channel, alarm));
    }
}

pub struct Startup {
    event: BindingEvent,
    notice: watch::Sender<u64>,
}

impl BindingEvents for Startup {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        let due = channel == self.event.channel_id && after < self.event.seq;
        Ok(due.then(|| self.event.clone()).into_iter().collect())
    }

    fn subscribe(&self, _: u64) -> watch::Receiver<u64> {
        self.notice.subscribe()
    }
}

type FactsHook = Option<Box<dyn FnOnce() + Send>>;

pub struct TestHost {
    pub posts: Arc<Posts>,
    pub alarms: Alarms,
    sources: BTreeMap<u64, SourceId>,
    pub facts: Mutex<ActivationFacts>,
    pub on_facts: Mutex<FactsHook>,
    pub sessions: Mutex<BTreeMap<u64, String>>,
    pub(crate) busy: std::sync::atomic::AtomicBool,
    pub permit: Mutex<Option<Arc<crate::services::tui_o::ownership::execution::OwnerPermit>>>,
}

impl TestHost {
    pub fn new(sources: impl IntoIterator<Item = (u64, SourceId)>) -> Arc<Self> {
        Self::with_posts(sources, Arc::default())
    }

    pub fn with_posts(
        sources: impl IntoIterator<Item = (u64, SourceId)>,
        posts: Arc<Posts>,
    ) -> Arc<Self> {
        Arc::new(Self {
            posts,
            alarms: Alarms::default(),
            sources: sources.into_iter().collect(),
            facts: Mutex::default(),
            on_facts: Mutex::default(),
            sessions: Mutex::default(),
            busy: Default::default(),
            permit: Mutex::default(),
        })
    }
}

impl HostIo for TestHost {
    type Port = Posts;
    type Lease = AnyLease;
    type Alarms = Alarms;
    type Bindings = Startup;

    fn port(&self) -> impl Future<Output = Arc<Posts>> + Send {
        std::future::ready(Arc::clone(&self.posts))
    }

    fn execution_permit(
        &self,
        _: u64,
    ) -> Option<Result<Arc<crate::services::tui_o::ownership::execution::OwnerPermit>, String>>
    {
        locked(&self.permit).clone().map(Ok)
    }

    fn lease(&self) -> AnyLease {
        AnyLease
    }

    fn alarms(&self) -> Alarms {
        self.alarms.clone()
    }

    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<Startup> {
        let source = self.sources.get(&channel).cloned();
        let source = source.unwrap_or_else(|| panic!("no source for channel {channel}"));
        let received_at = chrono::Utc::now();
        let evidence = BindingEvidence {
            hook_event: "SessionStart".into(),
            received_at,
            reclaims: false,
        };
        let record = BindingRecord::Bound {
            old: None,
            new: BindingTarget::Source(source),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence,
        };
        let event = BindingEvent {
            seq: 1,
            channel_id: channel,
            provider,
            tmux_session: locked(&self.sessions)
                .get(&channel)
                .cloned()
                .unwrap_or_else(|| format!("host-{channel}")),
            execution_nonce: "host".into(),
            record,
            committed_at: received_at,
        };
        let notice = watch::channel(1).0;
        Arc::new(Startup { event, notice })
    }

    fn late_adopt_enabled(&self) -> bool {
        crate::services::tui_o::cutover::boot_snapshot()
            .is_some_and(|boot| boot.late_adopt_capable())
    }

    fn activation_facts(
        &self,
        _: u64,
        _: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
        if let Some(hook) = locked(&self.on_facts).take() {
            hook();
        }
        std::future::ready(Ok(locked(&self.facts).clone()))
    }

    async fn intake_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Result<FencedFacts, String> {
        let facts = self.activation_facts(channel, provider).await?;
        Ok(FencedFacts {
            hold: crate::db::o_channel_activation::IntakeFence::unheld(),
            facts,
        })
    }

    fn intake_busy(&self, _: u64) -> impl Future<Output = bool> + Send {
        std::future::ready(self.busy.load(std::sync::atomic::Ordering::SeqCst))
    }
}

#[cfg(unix)]
#[tokio::test]
async fn first_claude_activation_alarms_if_adoption_was_already_decided() {
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_o::store::{OStore, StoreConfig, no_channel_store};
    use crate::services::tui_o::writer::adoption;
    use futures::FutureExt;

    let channel = 82_705;
    for (provider, state) in [
        (ShadowProvider::Claude, Adoption::Held),
        (ShadowProvider::Claude, Adoption::Released),
        (ShadowProvider::Codex, Adoption::Held),
        (ShadowProvider::Codex, Adoption::Released),
    ] {
        let runtime = tempfile::tempdir().unwrap();
        let root = runtime.path();
        let path = root.join("bound.jsonl");
        std::fs::write(&path, b"{\"type\":\"assistant\"}\n").unwrap();
        let source = source_id_for("s1", &path).unwrap();
        let io = TestHost::new([(channel, source)]);
        if provider == ShadowProvider::Claude {
            assert!(adoption::holds_output(
                &*io.bindings(channel, provider),
                channel
            ));
        }

        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
            .unwrap()
            .unwrap();
        let candidate = Candidate::new(state).with_fixture_scope(channel);
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        let claim = Arc::new(Readiness::default())
            .claim(
                channel,
                crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
            )
            .unwrap();
        let (signal, stopping) = watch::channel(false);
        let start = first_init::start(
            &io,
            (channel, provider),
            root,
            store,
            &candidate,
            (&gate, &stopping, &claim),
        );
        assert!(
            matches!(start.now_or_never(), Some(None)),
            "{provider:?} {state:?}"
        );
        let raised = locked(&io.alarms.0).clone();
        let cause = format!("adoption is already {state:?}");
        assert!(
            matches!(
                (state, &raised[..]),
                (Adoption::Held, [(at, WriterAlarm::Halted { detail })])
                    | (Adoption::Released, [(at, WriterAlarm::Released { detail })])
                    if *at == channel && detail.contains(&cause)
            ),
            "{provider:?} {state:?}: {raised:?}"
        );
        assert_eq!(candidate.peek(), state);
        assert!(no_channel_store(root, channel));
        drop(signal);
        claim.release();
    }
}
