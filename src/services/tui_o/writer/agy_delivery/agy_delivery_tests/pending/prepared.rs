use super::super::*;
use super::*;
use crate::config::session_hosts::force_config_for_test;
use crate::services::agy_acp::relay::{Direction, Prefix, Record, launch::serve, steering_tests};
use crate::services::claude::herdr_turn::boot_launch_host;
use crate::services::provider::ProviderKind;
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::session_host::herdr_for_test::{
    launch_host::SocketHerdrLaunchHost, transport::HerdrSocketConfig,
};
use crate::services::stream_json_cli::{ConfiguredToolPolicy, ProviderTurnRequest};
use crate::services::tui_o::store::agy_delivery::survey;
use crate::services::turn_host;
use std::os::unix::{fs::PermissionsExt, net::UnixListener};

const CHANNEL: u64 = 1_479_671_299_170_000_088;

const AGY: &str = r#"#!/bin/sh
[ "$1" = acp ] || { echo 1.0.0; exit 0; }
sid=7c9e6679-7425-40de-944b-e07fc1f90ae7
say() {
  printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$sid" "$1"
}
done_with() {
  printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$1"
}
IFS= read -r line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
IFS= read -r line
printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"%s"}}\n' "$sid"
IFS= read -r line
say initial
done_with 3
case "$line" in
  *asks-later*) printf '{"jsonrpc":"2.0","id":"late","method":"session/request_permission","params":{"sessionId":"%s","options":[{"kind":"allow_once","optionId":"once"}]}}\n' "$sid" ;;
  *talks-later*) say 'on its own' ;;
esac
while IFS= read -r line; do
  case "$line" in
    *session/prompt*)
      say delivered
      done_with "$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')" ;;
  esac
done
"#;

struct Rig {
    pool: sqlx::PgPool,
    root: PathBuf,
    owner: HostedOwner,
    gate: Arc<OwnershipGate>,
    epoch: u64,
    host: Arc<Host>,
    transition: Transition,
    wire: Wire,
}

impl Rig {
    fn request(&self, prompt: &str) -> ProviderTurnRequest {
        ProviderTurnRequest::for_discord_turn(
            ProviderKind::Antigravity,
            prompt.into(),
            None,
            ConfiguredToolPolicy::from_legacy_allowed_tools(&[]),
            None,
            self.root.clone(),
            None,
            false,
            WAIT_CAP,
            None,
            Some(CHANNEL),
        )
        .unwrap()
    }

    fn session_key(&self) -> String {
        let owner = &self.owner;
        format!(
            "antigravity/{}/{}:{}",
            owner.discord_token_hash, owner.owner_node, owner.logical_key
        )
    }

    async fn prepare(&self, request: &ProviderTurnRequest) -> Result<Placement, ProduceFailure> {
        let transition =
            UnplacedLease::try_acquire(&self.transition, ChannelId::new(CHANNEL)).unwrap();
        let port = OwnerPort {
            close_unrecorded: |_, _| panic!("fixture owns no unrecorded execution"),
            retire_bound: |_, _, _| panic!("fixture owns no bound execution"),
        };
        let (mut placement, _) = prepare_recorded(
            &self.root,
            &self.pool,
            (CHANNEL, CHANNEL),
            (&self.session_key(), &self.owner.discord_token_hash),
            request,
            ProviderExecutionContext::default(),
            (&transition, (&self.gate, self.epoch), port),
        )
        .await?;
        placement.host = self.host.clone();
        Ok(placement)
    }

    async fn deliver(&self, request: &ProviderTurnRequest, placement: Placement, message: u64) {
        let lease = TurnLease {
            key: TurnKey {
                destination: id(CHANNEL),
                id: id(message),
                nonce: Uuid::new_v4(),
            },
            revision: id(1),
        };
        let execution = placement.nonce();
        let transcript = TranscriptSource {
            session_key: self.session_key(),
            logical_channel: CHANNEL,
            channel_name: None,
            dispatch_id: None,
            user_text: request.prompt.clone(),
            default_usage_profile: true,
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: true,
        };
        let turn = ApprovedTurn {
            heartbeat_interval: Duration::from_secs(30),
            handoff: None,
            placement,
            request,
            pool: &self.pool,
            root: &self.root,
            gate: &self.gate,
            epoch: id(self.epoch),
            lease,
            origin: None,
            inputs: &[],
            transcript: &transcript,
        };
        let plan = Box::pin(produce_recorded(turn, &self.wire, &Delivery))
            .await
            .unwrap();
        lease
            .settle_session(&self.pool, &self.owner.discord_token_hash, Some(execution))
            .await
            .unwrap();
        let effects = Effects::default();
        let (root, wire) = (self.root.as_path(), &self.wire);
        assert!(
            finish_recorded(
                root, &self.gate, self.epoch, &plan, wire, &Delivery, &effects
            )
            .await
            .unwrap()
        );
    }

    fn texts(&self) -> Vec<String> {
        let posts = contents(&self.wire);
        posts.into_iter().filter(|p| !p.starts_with("-#")).collect()
    }

    fn reserve(&self, key: TurnKey, execution: Uuid) {
        let lease = TurnLease {
            key,
            revision: id(1),
        };
        let source = (execution, &[][..], None);
        let journal =
            LiveReplay::reserve_recorded(&self.root, &self.gate, self.epoch, lease, source, None);
        drop(journal.unwrap());
    }
}

struct Log(PathBuf, crate::services::agy_acp::relay::Header);

impl Log {
    fn count(&self, pick: impl Fn(&Record) -> bool) -> usize {
        let mut prefix = Prefix::open(&self.0, &self.1).unwrap();
        let end = prefix.durable_end().unwrap();
        std::iter::from_fn(|| prefix.next_until(end).unwrap())
            .filter(|entry| pick(&entry.record))
            .count()
    }

    async fn holds(&self, needle: &str) {
        let inbound = |record: &Record| {
            matches!(record, Record::Inbound { raw, .. }
                if String::from_utf8_lossy(raw).contains(needle))
        };
        while self.count(inbound) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn replies(&self) -> usize {
        self.count(|record| {
            matches!(record, Record::Accepted { action, .. }
                if action.direction == Direction::Response)
        })
    }

    fn prompts(&self) -> usize {
        self.count(|record| {
            matches!(record, Record::Accepted { action, .. }
                if action.key.starts_with("foreground-prompt:"))
        })
    }
}

fn after_a_settled_turn(first: &str, check: impl AsyncFnOnce(&Rig, Log)) {
    let runtime_root = crate::config::TestRuntimeRootGuard::new();
    let root = runtime_root.path().to_owned();
    let _enabled = steering_tests::enable();
    let cli = root.join("agy");
    std::fs::write(&cli, AGY).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _cli = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_AGY_PATH",
        &cli,
    );
    let socket = root.join("herdr.sock");
    let _server = UnixListener::bind(&socket).unwrap();
    let (node, key, session) = ("test-node", "herdr.default", "agentdesk");
    let config: crate::config::Config = serde_json::from_value(json!({
        "server": {},
        "cluster": {"instance_id": node},
        "agents": [{"id": "fixture", "name": "Fixture", "channels": {
            "antigravity": {"id": CHANNEL.to_string(), "runtime": "tui"}
        }}],
        "session_hosts": {"herdr": {
            "endpoints": {key: {
                "mode": "legacy_dedicated", "execution_node": node, "socket_path": socket,
                "herdr_home": root, "herdr_session": session
            }},
            "channels": {CHANNEL.to_string(): key}
        }}
    }))
    .unwrap();
    let mut witness = ServerWitness::for_test(1);
    witness.socket = socket.clone();
    let placed = Arc::new(PlacedShell {
        reads: AtomicUsize::new(0),
        label: Mutex::default(),
        witness,
        started: SystemTime::now(),
        pane: AtomicBool::new(true),
        child: AtomicBool::new(true),
        root: AtomicBool::new(true),
        closes: AtomicUsize::new(0),
        close_root_reads: Mutex::new(None),
        provider: AtomicBool::new(true),
        provider_context: Mutex::new(None),
        revoke_at_write: Mutex::default(),
    });
    let endpoint = HerdrEndpoint::new_for_test(node, key, &socket, session).unwrap();
    let shell = placed.clone();
    let force = move || {
        let launch =
            SocketHerdrLaunchHost::new(vec![endpoint.clone()], HerdrSocketConfig::default());
        let registry = HerdrRegistry::with_transport(endpoint.clone(), shell.clone())
            .with_launch_host(launch)
            .with_reads((
                |transport, _| RestoreResume::Off {
                    witness: transport.server_witness().unwrap(),
                },
                shell.clone(),
            ));
        (force_config_for_test(&config), force_for_test(registry))
    };
    let _forced = force();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || std::mem::forget(force()))
        .build()
        .unwrap();
    runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let turns = async {
            let gate = Arc::new(OwnershipGate::default());
            let place = turn_host::recorded_endpoint(CHANNEL, CHANNEL).unwrap();
            let mut owner = test_support::owner(&CHANNEL.to_string());
            owner.provider = "antigravity".into();
            owner.logical_key = "AgentDesk-antigravity-hosted".into();
            owner.runtime_root = root.display().to_string();
            let rig = Rig {
                epoch: gate.acquired(),
                gate,
                host: Arc::new(Host {
                    witness: boot_launch_host().unwrap().current_witness(&place).unwrap(),
                    first: HerdrCreateOutcome::Created {
                        pane_id: "w1:p1".into(),
                    },
                    revoke_during_bind: None,
                    creates: AtomicUsize::new(0),
                    reads: AtomicUsize::new(0),
                }),
                transition: Transition {
                    locks: SessionTransitionLocks::default(),
                    token: owner.discord_token_hash.clone(),
                },
                wire: Wire::default(),
                pool,
                root: root.clone(),
                owner,
            };
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                     discord_token_hash, channel_id, instance_id)
                 VALUES ($1, 'antigravity', 'idle', 'discord_channel', $2, $3, $4)",
            )
            .bind(rig.session_key())
            .bind(&rig.owner.discord_token_hash)
            .bind(&rig.owner.channel_id)
            .bind(&rig.owner.owner_node)
            .execute(&rig.pool)
            .await
            .unwrap();
            let request = rig.request(first);
            let placement = rig.prepare(&request).await.unwrap();
            assert!(!placement.reattach && !placement.resumes());
            let launch = placement.launch.clone();
            let nonce = launch.plan().nonce();
            let context = context_path(&rig.owner.provider, &nonce).unwrap();
            *placed.provider_context.lock().unwrap() = Some(context.display().to_string());
            let spec = launch.dir().parent().unwrap().join("spec.json");
            let running = tokio::spawn(async move { serve(&spec).await });
            rig.deliver(&request, placement, CHANNEL + 10).await;
            assert_eq!(rig.texts(), ["initial"]);
            record_custody_scan(&root, [CHANNEL]);
            let log = Log(launch.dir().to_owned(), launch.header().clone());
            check(&rig, log).await;
            assert_eq!(rig.host.creates.load(SeqCst), 1);
            running.abort();
        };
        await_within(turns, WAIT_CAP).await;
    });
}

#[test]
fn prepare_recorded_hands_over_a_pending_permission_without_a_watcher_pg() {
    after_a_settled_turn("asks-later", async |rig: &Rig, log: Log| {
        log.holds("request_permission").await;
        assert_eq!((log.replies(), log.prompts()), (0, 1));
        let request = rig.request("followup");
        let placement = rig.prepare(&request).await.unwrap();
        assert!(placement.reattach && placement.resumes());
        assert_eq!((log.replies(), log.prompts()), (0, 1));
        rig.deliver(&request, placement, CHANNEL + 11).await;
        assert_eq!((log.replies(), log.prompts()), (1, 2));
        assert_eq!(rig.texts(), ["initial", "delivered"]);
    });
}

#[test]
fn prepare_recorded_passes_an_open_autonomous_journal_pg() {
    after_a_settled_turn("talks-later", async |rig: &Rig, log: Log| {
        log.holds("on its own").await;
        let relay = (log.0.clone(), log.1.clone());
        let execution = relay.1.execution_nonce;
        let port = (recovery_tests::share(&rig.wire), Delivery, Settled);
        autonomous::watch(rig.root.clone(), relay, rig.gate.clone(), port);
        let alone = || {
            let states = survey(&rig.root, CHANNEL).unwrap();
            states.into_iter().find(|state| state.autonomous())
        };
        while alone().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let request = rig.request("followup");
        let placement = rig.prepare(&request).await.unwrap();
        assert!(placement.reattach);
        assert!(!alone().unwrap().is_terminal());
        rig.deliver(&request, placement, CHANNEL + 11).await;
        assert_eq!((log.replies(), log.prompts()), (0, 2));
        while !alone().unwrap().is_terminal() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let state = alone().unwrap();
        assert_eq!(
            state.restore_plan().unwrap().done_body(),
            Some("on its own")
        );
        let mut prefix = Prefix::open(&log.0, &log.1).unwrap();
        let end = prefix.durable_end().unwrap();
        let accepted = std::iter::from_fn(|| prefix.next_until(end).unwrap())
            .filter(|entry| {
                matches!(&entry.record, Record::Accepted { action, .. }
                    if action.key.starts_with("foreground-prompt:"))
            })
            .last()
            .unwrap();
        assert_eq!(state.last_seq, accepted.span.start);
        assert!(state.lease().key.is_autonomous(execution));
        let mut texts = rig.texts();
        texts.sort();
        assert_eq!(texts, ["delivered", "initial", "on its own"]);
    });
}

#[test]
fn prepare_recorded_still_refuses_an_open_foreground_journal_pg() {
    after_a_settled_turn("asks-later", async |rig: &Rig, log: Log| {
        log.holds("request_permission").await;
        let open = TurnKey {
            destination: id(CHANNEL),
            id: id(CHANNEL + 11),
            nonce: Uuid::new_v4(),
        };
        rig.reserve(open, log.1.execution_nonce);
        let refused = rig.prepare(&rig.request("followup")).await;
        assert!(matches!(refused, Err(ProduceFailure::Unsent(reason))
            if reason == "agy recorded execution is still unsettled"));
        assert_eq!((log.replies(), log.prompts()), (0, 1));
    });
}

struct Settled;

impl Projection for Settled {
    async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
        Ok(())
    }

    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        Ok(QueueEvidence::CheckedEmpty)
    }
}
