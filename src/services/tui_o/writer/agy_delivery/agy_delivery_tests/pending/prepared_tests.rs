use super::super::*;
use super::*;
use crate::config::session_hosts::force_config_for_test;
use crate::services::agy_acp::lifecycle_tests::{alive, pid_file};
use crate::services::agy_acp::relay::{
    Prefix, Record, launch::serve, retire_quiet, steering_tests,
};
use crate::services::agy_acp::{ProviderTurnRequest, ToolPolicy};
use crate::services::provider::ProviderKind;
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::session_host::registry::session_core_rig_tests::{World, boot_config};
use crate::services::tui_o::store::agy_delivery::survey;
use std::os::unix::fs::PermissionsExt;
use tokio::task::AbortHandle;

const CHANNEL: u64 = 1_479_671_299_176_000_000;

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
  *leaves-tool*) sleep 600 >/dev/null 2>&1 & echo $! > "${0%/*}/tool.pid" ;;
  *detaches-tool*) python3 -c 'import os, time; os.setsid(); time.sleep(600)' >/dev/null 2>&1 & echo $! > "${0%/*}/tool.pid" ;;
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
    transition: Transition,
    wire: Wire,
    world: Arc<Mutex<World>>,
}

impl Rig {
    fn request(&self, prompt: &str) -> ProviderTurnRequest {
        ProviderTurnRequest::for_discord_turn(
            (ProviderKind::Antigravity, Some(CHANNEL)),
            prompt.into(),
            None,
            ToolPolicy::default(),
            Default::default(),
            self.root.clone(),
            WAIT_CAP,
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
        let (placement, _) = prepare_recorded(
            &self.root,
            &self.pool,
            (CHANNEL, CHANNEL),
            (&self.session_key(), &self.owner.discord_token_hash),
            request,
            ProviderExecutionContext::default(),
            (&transition, (&self.gate, self.epoch)),
        )
        .await?;
        Ok(placement)
    }

    async fn deliver(&self, request: &ProviderTurnRequest, placement: Placement, message: u64) {
        let lease = turn_lease(CHANNEL, message);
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
            prompt_context: None,
        };
        let turn = ApprovedTurn {
            cancel: None,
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
        let (plan, live) = Box::pin(produce_recorded(turn, &self.wire, &Delivery))
            .await
            .unwrap();
        drop(live);
        lease
            .settle_session(
                &self.pool,
                &self.owner.discord_token_hash,
                Some(execution),
                None,
            )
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

struct Log(
    PathBuf,
    crate::services::agy_acp::relay::Header,
    AbortHandle,
);

impl Log {
    async fn stopped(&self) {
        while !self.2.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn starts(&self, pick: impl Fn(&Record) -> bool) -> Vec<u64> {
        let mut prefix = Prefix::open(&self.0, &self.1).unwrap();
        let end = prefix.durable_end().unwrap();
        std::iter::from_fn(|| prefix.next_until(end).unwrap())
            .filter_map(|entry| pick(&entry.record).then_some(entry.span.start))
            .collect()
    }

    async fn holds(&self, needle: &str) {
        let inbound = |record: &Record| {
            matches!(record, Record::Inbound { raw, .. }
                if String::from_utf8_lossy(raw).contains(needle))
        };
        while self.starts(inbound).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn accepted(&self, kind: &str) -> Vec<u64> {
        self.starts(|record| {
            matches!(record, Record::Accepted { action, .. } if action.key.starts_with(kind))
        })
    }

    fn sent(&self) -> (usize, usize) {
        let count = |kind| self.accepted(kind).len();
        (count("reply:"), count("foreground-prompt:"))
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
    let core = agy_core();
    let mut config = boot_config(
        (
            "test-node",
            &CHANNEL.to_string(),
            &ProviderKind::Antigravity,
        ),
        core.kind(),
        &[&core],
    );
    config.agy_acp.enabled = true;
    config.session_hosts.herdr_core.channels.clear();
    config.session_hosts.herdr_core.default_endpoint = Some("core".into());
    let force = move || force_config_for_test(&config);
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
            let mut owner = test_support::owner(&CHANNEL.to_string());
            owner.provider = "antigravity".into();
            owner.logical_key = "AgentDesk-antigravity-hosted".into();
            owner.runtime_root = root.display().to_string();
            let rig = Rig {
                epoch: gate.acquired(),
                gate,
                transition: Transition {
                    locks: SessionTransitionLocks::default(),
                    token: owner.discord_token_hash.clone(),
                },
                wire: Wire::default(),
                world: core.shared_world(),
                pool,
                root: root.clone(),
                owner,
            };
            let history = (first == "after-move").then(|| {
                let nonce = Uuid::new_v4().simple().to_string();
                let mut record = test_support::record(&rig.owner, &nonce, HostedState::Bound);
                let at = record.location.as_mut().unwrap();
                at.host = "herdr".into();
                at.endpoint_config_key = "retired".into();
                at.socket_addr = root.join("old.sock").display().to_string();
                record.expected.as_mut().unwrap().binding_provider = rig.owner.provider.clone();
                record.source_ref.initial_source = Some(format!(
                    "{}:{}",
                    Uuid::new_v4(),
                    root.join("ar").join(nonce).join("relay").display()
                ));
                test_support::wire(&record)
            });
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                     discord_token_hash, channel_id, instance_id, hosted_execution)
                 VALUES ($1, 'antigravity', 'idle', 'discord_channel', $2, $3, $4, $5)",
            )
            .bind(rig.session_key())
            .bind(&rig.owner.discord_token_hash)
            .bind(&rig.owner.channel_id)
            .bind(&rig.owner.owner_node)
            .bind(history)
            .execute(&rig.pool)
            .await
            .unwrap();
            let request = rig.request(first);
            let placement = rig.prepare(&request).await.unwrap();
            assert!(!placement.reattach && !placement.resumes());
            let launch = placement.launch.clone();
            let spec = launch.dir().parent().unwrap().join("spec.json");
            let running = tokio::spawn(async move { serve(&spec, |_, _| {}).await });
            rig.deliver(&request, placement, CHANNEL + 10).await;
            assert_eq!(rig.texts(), ["initial"]);
            record_custody_scan(&root, [CHANNEL]);
            let log = Log(
                launch.dir().to_owned(),
                launch.header().clone(),
                running.abort_handle(),
            );
            check(&rig, log).await;
            assert_eq!(core.world().sessions.len(), 1);
            running.abort();
        };
        await_within(turns, WAIT_CAP).await;
    });
}

#[test]
fn agy_first_input_after_retired_host_reaches_acp_once_pg() {
    after_a_settled_turn("after-move", async |rig: &Rig, log: Log| {
        assert_eq!(log.sent().1, 1);
        let request = rig.request("followup");
        let placement = rig.prepare(&request).await.unwrap();
        rig.deliver(&request, placement, CHANNEL + 11).await;
        assert_eq!(rig.texts(), ["initial", "delivered"]);
        assert_eq!(log.sent().1, 2);
    });
}

#[test]
fn recorded_close_requires_owned_children_gone_pg() {
    after_a_settled_turn("leaves-tool", async |rig: &Rig, log: Log| {
        let tool = pid_file(&rig.root, "tool.pid");
        log.2.abort();
        log.stopped().await;
        rig.world.lock().unwrap().sessions[0].end(None);
        assert!(alive(tool));
        let placement = rig.prepare(&rig.request("followup")).await.unwrap();
        assert!(!placement.reattach && !alive(tool));
    });
    after_a_settled_turn("detaches-tool", async |rig: &Rig, log: Log| {
        let tool = pid_file(&rig.root, "tool.pid");
        while unsafe { libc::getsid(tool as i32) } != tool as i32 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        loop {
            let end = Prefix::open(&log.0, &log.1).unwrap().durable_end().unwrap();
            if retire_quiet(&log.0, log.1.clone(), end).await.unwrap() {
                break;
            }
        }
        log.stopped().await;
        assert!(!alive(tool));
        assert!(
            !log.starts(|record| matches!(record, Record::Seal))
                .is_empty()
        );
    });
}

#[test]
fn prepare_recorded_hands_over_a_pending_permission_without_a_watcher_pg() {
    after_a_settled_turn("asks-later", async |rig: &Rig, log: Log| {
        log.holds("request_permission").await;
        assert_eq!(log.sent(), (0, 1));
        let request = rig.request("followup");
        let placement = rig.prepare(&request).await.unwrap();
        assert!(placement.reattach && placement.resumes());
        assert_eq!(log.sent(), (0, 1));
        rig.deliver(&request, placement, CHANNEL + 11).await;
        assert_eq!(log.sent(), (1, 2));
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
        assert_eq!(log.sent(), (0, 2));
        while !alone().unwrap().is_terminal() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let state = alone().unwrap();
        assert_eq!(
            state.restore_plan().unwrap().done_body(),
            Some("on its own")
        );
        let prompts = log.accepted("foreground-prompt:");
        assert_eq!(Some(&state.last_seq), prompts.last());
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
        assert_eq!(log.sent(), (0, 1));
    });
}
