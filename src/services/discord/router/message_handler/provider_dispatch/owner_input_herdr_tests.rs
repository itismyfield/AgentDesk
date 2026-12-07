//! The owner's launch hook at each Herdr and Codex create driver's hand-over point: a real Herdr
//! socket rig or tmux server, the owner's V2 actor, and what reached the pane.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::services::discord::queue_io::input_owner::admission::{
    AdmissionTicket, TurnBind, admit, exact_turn,
};
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use scope::Lineage;
use serde_json::{Value, json};
use std::sync::Arc;

#[path = "owner_input_herdr_attached_tests.rs"]
mod attached;
#[path = "owner_input_herdr_busy_operation_tests.rs"]
mod busy_operation;
pub(in super::super) use busy_operation::{ObservedRegistration, live_source};
#[path = "owner_input_herdr_pending_tests.rs"]
mod pending;
#[path = "owner_input_herdr_seed_tests.rs"]
mod seed;

const PROMPT: &str = "owner herdr first prompt";

/// Claude's idle composer, as Herdr reads the pane.
fn claude_ready() -> Value {
    let border = "─".repeat(52);
    let text = format!(
        "✻ Baked for 2s\n\n{border}\n❯ \n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
    );
    json!({"type":"pane_read","read":{"pane_id":PANE,"source":"recent_unwrapped","text":text,
        "revision":1,"truncated":false}})
}

/// Codex's empty composer, as Herdr reads the pane.
fn codex_ready() -> Value {
    json!({"type":"pane_read","read":{"pane_id":PANE,"source":"recent_unwrapped",
        "text":"\n› \ngpt-5.4 xhigh · /tmp","revision":1,"truncated":false}})
}

/// An owner over a real Herdr rig whose provider runs `execution` under the logical session
/// `logical`, with one admitted original on `channel`.
pub(in super::super) struct HerdrOwner {
    pub(in super::super) rig: HerdrRig,
    pub(in super::super) runtime: tokio::runtime::Runtime,
    _registry: ChannelMailboxRegistry,
    pub(in super::super) mailbox: ChannelMailboxHandle,
    ticket: AdmissionTicket,
    pub(in super::super) original: PendingQueueItem,
    pub(in super::super) channel: u64,
    pub(in super::super) logical: String,
    execution: String,
    context: std::path::PathBuf,
    pub(in super::super) _dir: tempfile::TempDir,
}

impl HerdrOwner {
    pub(in super::super) fn start(provider: &str, channel: u64) -> Self {
        Self::start_with(provider, channel, PROMPT)
    }

    fn start_with(provider: &str, channel: u64, prompt: &str) -> Self {
        let rig = HerdrRig::start();
        let execution = uuid::Uuid::new_v4().simple().to_string();
        let context = rig.context(&execution);
        rig.run_provider(&context, false);
        let logical = format!("AgentDesk-{provider}-owned-{channel}");
        let marker = crate::services::tmux_common::session_temp_path(&logical, "host_kind");
        std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, "herdr").unwrap();
        let open = admit_herdr_here;
        open();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(open)
            .build()
            .unwrap();
        let entered = runtime.enter();
        let registry = ChannelMailboxRegistry::default();
        let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
        let id = 8_000_000_000_000_009_000 + channel % 1000;
        let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
            "message_id":id,"channel_id":channel,"source_message_ids":[id],
            "queued_generation":1,"text":prompt}))
        .unwrap();
        let ticket = AdmissionTicket::new();
        runtime.block_on(async {
            let dir = crate::services::discord::runtime_store::discord_pending_queue_root()
                .unwrap()
                .join(format!("{provider}/input-owner-herdr-cold"));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!("{channel}.json"));
            mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
            let admitted = admit(&mailbox, &original, ticket.clone()).await;
            assert!(matches!(
                admitted,
                crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
            ));
        });
        drop(entered);
        Self {
            rig,
            runtime,
            _registry: registry,
            mailbox,
            ticket,
            original,
            channel,
            logical,
            execution,
            context,
            _dir: tempfile::tempdir().unwrap(),
        }
    }

    /// The recorded execution of the rig's pane, `state` as the turn host read it.
    pub(in super::super) fn record(&self, provider: &str, state: HostedState) -> HostedExecution {
        let owner = HostedOwner {
            provider: provider.into(),
            discord_token_hash: "owned-herdr".into(),
            channel_id: self.channel.to_string(),
            logical_key: self.logical.clone(),
            owner_node: NODE.into(),
            runtime_root: "/adk/runtime".into(),
        };
        HostedExecution {
            schema: 1,
            state,
            execution_nonce: self.execution.clone(),
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: self.rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: PANE.into(),
            }),
            expected: Some(self.rig.expected(&self.execution)),
            source_ref: SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: owner.channel_id.clone(),
                provider: provider.into(),
                logical_key: self.logical.clone(),
                execution_nonce: self.execution.clone(),
                initial_source: None,
                baseline_event_seq: None,
            },
            owner,
        }
    }

    /// The dispatch owner waiting for a `wanted` hand-over, prepared before any launch on a
    /// target that names no execution the driver will observe.
    fn wait_for(&self, provider: &str, wanted: Lineage) -> scope::LaunchGuard {
        scope::install_launch(self.hook(provider, "herdr", wanted))
    }

    fn hook(&self, provider: &str, host: &str, wanted: Lineage) -> scope::LaunchHook {
        self.hook_with(provider, host, wanted, PROMPT)
    }

    /// As `hook`, with `prompt` as the turn's text.
    fn hook_with(
        &self,
        provider: &str,
        host: &str,
        wanted: Lineage,
        prompt: &str,
    ) -> scope::LaunchHook {
        created(
            self.registration(provider, host),
            prompt.into(),
            (wanted, None),
            (None, reply_once(None)),
        )
    }

    /// The registration of the original on `host`, prepared before any launch on a target that
    /// names no execution the driver will observe.
    fn registration(&self, provider: &str, host: &str) -> Registration {
        let nonce = format!("{:032x}", self.channel);
        Registration {
            native: None,
            mailbox: self.mailbox.clone(),
            execution: Execution::LocalTui,
            origin: InputOrigin::Discord,
            phase: target::Phase::Absent,
            attempt: json!({"nonce":nonce,"provider":provider,
                "target":{"host":host,"owner":self.logical,"root":"/prepared",
                    "execution_nonce":"0".repeat(32)},
                "source":{"kind":"pre_source","expected_session_id":null,
                    "expected_transcript":null,"binding_watermark":null}}),
            sources: vec![self.original.message_id.to_string()],
            transcript: self._dir.path().join("unused.jsonl"),
            program: "tmux".into(),
            herdr: None,
            author: "7".into(),
            name: "tester".into(),
            clock: Arc::new(|| 10_000),
            timing: &crate::services::claude_tui::busy_inject::TIMING,
            until_done: None,
            native_pin_submitted: None,
            observation: None,
            recovery: Default::default(),
        }
    }

    fn snapshot(&self) -> Value {
        self.runtime
            .block_on(self.mailbox.v2_request(|s| s.as_ref().unwrap().json()))
            .unwrap()
    }

    fn bind(&self) -> TurnBind {
        self.runtime
            .block_on(exact_turn(&self.mailbox, &self.ticket, &self.original))
            .unwrap()
    }

    /// Delivered once: the write types exactly `typed`, outside any bracketed-paste wrapper, and
    /// one Enter follows.
    fn delivered_once(&self, typed: &str) {
        let sends = self.rig.sends();
        assert_eq!(sends.len(), 2, "{sends:?}");
        let sent = sends[0]["text"].as_str().unwrap_or_default();
        let unwrapped = sent
            .strip_prefix("\u{1b}[200~")
            .and_then(|s| s.strip_suffix("\u{1b}[201~"));
        assert_eq!(unwrapped.unwrap_or(sent), typed, "{sends:?}");
        assert_eq!(sends[1]["keys"], json!(["enter"]));
        let snapshot = self.snapshot();
        assert!(snapshot["head_injection"].is_null(), "{snapshot}");
        assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
        assert!(matches!(self.bind(), TurnBind::Settled(_)));
    }

    /// Nothing reserved, nothing written: the original stays queued for its own driver.
    fn untouched(&self) {
        assert!(self.rig.sends().is_empty(), "{:?}", self.rig.sends());
        let snapshot = self.snapshot();
        assert!(snapshot["head_injection"].is_null(), "{snapshot}");
        assert_eq!(snapshot["items"][0]["text"], PROMPT, "{snapshot}");
        assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
        assert_eq!(self.bind(), TurnBind::NotArmed);
    }

    fn claude_turn<'a>(
        &'a self,
        pool: &'a sqlx::PgPool,
    ) -> crate::services::claude::herdr_turn::HerdrTurn<'a> {
        crate::services::claude::herdr_turn::HerdrTurn {
            pool,
            owner: self.record("claude", HostedState::Bound).owner,
            channel_id: self.channel,
            endpoint: self.endpoint(),
            row: None,
            prompt: PROMPT,
            working_dir: "/tmp",
            system_prompt: None,
            model: None,
            effort: None,
            hook_endpoint: None,
            cancel: None,
            session_id: None,
            force_fresh: false,
        }
    }

    fn codex_turn<'a>(
        &'a self,
        pool: &'a sqlx::PgPool,
    ) -> crate::services::codex::herdr_turn::CodexHerdrTurn<'a> {
        self.codex_turn_with(pool, PROMPT)
    }

    fn codex_turn_with<'a>(
        &'a self,
        pool: &'a sqlx::PgPool,
        prompt: &'a str,
    ) -> crate::services::codex::herdr_turn::CodexHerdrTurn<'a> {
        crate::services::codex::herdr_turn::CodexHerdrTurn {
            pool,
            owner: self.record("codex", HostedState::Pending).owner,
            channel_id: self.channel,
            endpoint: self.endpoint(),
            row: None,
            prompt,
            working_dir: "/tmp",
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            goals: None,
            compact_token_limit: None,
            cancel: None,
            bootstrap: false,
        }
    }

    pub(in super::super) fn endpoint(&self) -> HerdrLaunchEndpoint {
        HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: self.rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        }
    }
}

/// A pool for owner paths that do not read a hosted Pending row.
fn unused_pool(owner: &HerdrOwner) -> sqlx::PgPool {
    let _entered = owner.runtime.enter();
    sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused_owned_herdr_test")
        .unwrap()
}

/// Keeps the scope alive through the rendezvous on either a write or a refusal.
fn write_herdr_between(
    logical: &str,
    owner: &HerdrOwner,
    pane: &crate::services::session_host::HerdrTarget,
    between: &dyn Fn(),
) -> Result<(), String> {
    use crate::services::session_host::{HerdrMutation as Mutation, HostMutation};
    admit_herdr_here();
    let root = owner.rig.socket().display().to_string();
    let physical = format!("{root}#{PANE}");
    let target = json!({"host":"herdr","owner":logical,"root":root,"execution_nonce":"h"});
    scope::with_scope(
        "claude".into(),
        target,
        owner.channel,
        Arc::new(|_| Ok(())),
        Arc::new(|_, _| Ok(())),
        Arc::new(|_| Ok(())),
        || {
            let wrote = (|| {
                scope::bind_writer(&physical)?;
                pane.pin(Mutation::Input)
                    .map_err(|refusal| format!("{refusal:?}"))?;
                match pane.send_paste_for_test(logical) {
                    Ok(HostMutation::Confirmed) => Ok(()),
                    other => Err(format!("{other:?}")),
                }
            })();
            between();
            wrote
        },
    )
}

/// Through the real gate a second logical owner of a held pane gets no byte, another socket's pane
/// writes meanwhile, and the pane takes the second owner once the first scope ends.
#[test]
fn two_herdr_rigs_serialize_one_physical_pane_through_the_gate() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (a, b) = (
        HerdrOwner::start("claude", 7_272_608),
        HerdrOwner::start("claude", 7_272_609),
    );
    let gate = |owner: &HerdrOwner| {
        let _registry = owner.rig.registry_on_this_thread();
        crate::services::claude::herdr_turn::gate(&owner.record("claude", HostedState::Bound))
            .unwrap()
    };
    let (pane_a, pane_b) = (gate(&a), gate(&b));
    let (held, release) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
    // Results are asserted after the scope, so a failure never leaves the first writer parked.
    let (first, refused, other) = std::thread::scope(|threads| {
        let first = threads.spawn(|| {
            write_herdr_between("logical-a", &a, &pane_a, &|| {
                held.wait();
                release.wait();
            })
        });
        held.wait();
        let refused = threads
            .spawn(|| write_herdr_between("logical-b", &a, &pane_a, &|| {}))
            .join();
        let other = threads
            .spawn(|| write_herdr_between("logical-c", &b, &pane_b, &|| {}))
            .join();
        release.wait();
        (first.join().unwrap(), refused.unwrap(), other.unwrap())
    });
    assert_eq!(first, Ok(()));
    assert!(
        refused
            .as_ref()
            .is_err_and(|why| why.contains("owner_content_fence")),
        "same pane, second owner: {refused:?}"
    );
    assert_eq!(other, Ok(()), "another socket's pane");
    assert_eq!(
        write_herdr_between("logical-b", &a, &pane_a, &|| {}),
        Ok(()),
        "released"
    );
    let pasted = |owner: &HerdrOwner| {
        let sends = owner.rig.sends();
        let texts = sends.iter().filter_map(|send| send["text"].as_str());
        texts.map(str::to_owned).collect::<Vec<_>>()
    };
    let on_a = pasted(&a);
    assert_eq!(on_a.len(), 2, "{on_a:?}");
    assert!(
        on_a[0].contains("logical-a") && on_a[1].contains("logical-b"),
        "{on_a:?}"
    );
    assert_eq!(pasted(&b).len(), 1);
}

/// Herdr input admitted on this thread, as on an unstopped node.
fn admit_herdr_here() {
    let stop = std::env::temp_dir().join(format!("adk-oh-none-{}", uuid::Uuid::new_v4()));
    std::mem::forget(force_for_test(Admission::new(true, Some(stop))));
}
