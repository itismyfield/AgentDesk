use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
use crate::services::discord;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::inflight::RelayOwnerKind;
use crate::services::discord::turn_bridge::before_start_stop::consume_once as consume;
use crate::services::discord::turn_bridge::before_start_stop::{policy_intent, test_hooks};
use crate::services::discord::turn_finalizer::{TurnFinalizer, TurnKey};
use crate::services::discord::{SharedData, formatting::ReplaceLongMessageOutcome};
use crate::services::provider::CancelToken;
use crate::services::provider::ProviderKind;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
use crate::services::provider::herdr_before_start::seal_exit;
use crate::services::provider::herdr_before_start::{BeforeStartProof, ExitDecision};
use poise::serenity_prelude::UserId;
use poise::serenity_prelude::{ChannelId, MessageId};
use std::sync::Arc;
use std::sync::atomic::Ordering;

fn prepared(provider: ProviderKind, channel: u64) -> (Arc<CancelToken>, HostedOwner) {
    let actor = Arc::new(CancelToken::new());
    let owner = HostedOwner {
        provider: provider.as_str().into(),
        discord_token_hash: "test-token-hash".into(),
        channel_id: channel.to_string(),
        logical_key: format!("AgentDesk-{}-cold-{channel}", provider.as_str()),
        owner_node: "test-node".into(),
        runtime_root: "test-root".into(),
    };
    actor.prepare_herdr_interrupt(provider, &owner);
    (actor, owner)
}

/// A notice Discord showed by editing the turn's message.
async fn shown() -> Result<ReplaceLongMessageOutcome, String> {
    Ok(ReplaceLongMessageOutcome::EditedOriginal)
}

struct NoLaunch;
impl crate::services::claude::herdr_turn::HerdrTurnPorts for NoLaunch {
    fn child(
        &self,
        turn: &crate::services::claude::herdr_turn::HerdrTurn<'_>,
        nonce: &str,
    ) -> Result<Option<Arc<dyn crate::services::claude::herdr_turn::ChildExecution>>, String> {
        crate::services::claude::herdr_turn::child::of(turn, nonce)
    }

    fn owner_port(&self) -> crate::services::herdr_launch::OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
    fn launch_host(&self) -> Option<Arc<dyn crate::services::herdr_launch::HerdrLaunchHost>> {
        None
    }
    fn hook_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<crate::services::claude_tui::hook_server::HookEvent> {
        tokio::sync::broadcast::channel(1).1
    }
    fn attach(
        &self,
        _: &crate::services::claude::herdr_turn::AttachRequest<'_>,
    ) -> Result<bool, String> {
        panic!("no attach")
    }
    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &crate::services::session_host::HerdrTarget,
    ) -> Result<(), String> {
        panic!("no bound")
    }
}
impl crate::services::codex::herdr_turn::CodexHerdrPorts for NoLaunch {
    fn owner_port(&self) -> crate::services::herdr_launch::OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
    fn launch_host(&self) -> Option<Arc<dyn crate::services::herdr_launch::HerdrLaunchHost>> {
        None
    }
    fn attach(
        &self,
        _: &HostedOwner,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &crate::services::tui_prompt_dedupe::binding_events::SourceId,
        _: &crate::services::session_host::HerdrTarget,
    ) -> Result<bool, String> {
        panic!("no attach")
    }
    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &crate::services::session_host::HerdrTarget,
    ) -> Result<(), String> {
        panic!("no bound")
    }
}

pub(super) async fn actual_fresh_exit(
    actor: Arc<CancelToken>,
    owner: HostedOwner,
    provider: ProviderKind,
    stop_before: bool,
) {
    tokio::task::spawn_blocking(move || {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .unwrap();
        let endpoint = crate::services::herdr_launch::HerdrLaunchEndpoint {
            execution_node: "test-node".into(),
            config_key: "unused".into(),
            socket_addr: "unused".into(),
            herdr_session: "unused".into(),
        };
        let (sender, _) = std::sync::mpsc::channel();
        if stop_before {
            actor
                .herdr_interrupt_state()
                .unwrap()
                .user_stop
                .store(true, Ordering::Release);
        }
        let result = if provider == ProviderKind::Claude {
            crate::services::claude::herdr_turn::dispatch::execute(
                crate::services::claude::herdr_turn::HerdrTurn {
                    pool: &pool,
                    channel_id: owner.channel_id.parse().unwrap(),
                    owner,
                    endpoint,
                    row: None,
                    prompt: "cold",
                    working_dir: ".",
                    session_id: None,
                    force_fresh: false,
                    system_prompt: None,
                    model: None,
                    effort: None,
                    fast_mode: None,
                    hook_endpoint: None,
                    cancel: Some(actor.clone()),
                },
                &NoLaunch,
                sender,
            )
        } else {
            crate::services::codex::herdr_turn::execute(
                crate::services::codex::herdr_turn::CodexHerdrTurn {
                    pool: &pool,
                    channel_id: owner.channel_id.parse().unwrap(),
                    owner,
                    endpoint,
                    row: None,
                    prompt: "cold",
                    working_dir: ".",
                    system_prompt: None,
                    model: None,
                    effort: None,
                    allowed_tools: &[],
                    fast_mode: None,
                    goals: None,
                    compact_token_limit: None,
                    cancel: Some(actor.clone()),
                    bootstrap: false,
                },
                &NoLaunch,
                sender,
            )
        };
        assert_eq!(result.is_ok(), stop_before);
        if !stop_before {
            actor
                .herdr_interrupt_state()
                .unwrap()
                .user_stop
                .store(true, Ordering::Release);
        }
    })
    .await
    .unwrap();
}

/// One sealed policy close on a saved row, its mailbox actor and accounting, keyed at generation
/// 17 under its own test root.
struct Close {
    _root: Option<(tempfile::TempDir, crate::config::test_env::TestEnvVarGuard)>,
    _legacy: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    shared: Arc<SharedData>,
    fin: Arc<TurnFinalizer>,
    actor: Arc<CancelToken>,
    row: InflightTurnState,
    proof: BeforeStartProof,
}

impl Close {
    async fn open(channel: u64, shape: impl FnOnce(&mut InflightTurnState)) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let mut close = Self::open_in(17, channel, shape).await;
        close._root = Some((root, env));
        close
    }

    /// Opens under the runtime root the caller already set.
    async fn open_in(
        generation: u64,
        channel: u64,
        shape: impl FnOnce(&mut InflightTurnState),
    ) -> Self {
        let legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let provider = ProviderKind::Claude;
        let mut shared = discord::make_shared_data_for_tests_with_storage(None);
        let writable = Arc::get_mut(&mut shared).unwrap();
        writable.provider = provider.clone();
        writable.restart.current_generation = generation;
        let (actor, owner) = prepared(provider.clone(), channel);
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            1,
            channel + 1,
            channel + 2,
            "cold input".into(),
            None,
            Some(owner.logical_key.clone()),
            None,
            None,
            0,
        );
        row.turn_nonce = actor.turn_nonce().map(str::to_owned);
        shape(&mut row);
        assert!(
            discord::mailbox_try_start_turn_kinded(
                &shared,
                ChannelId::new(channel),
                actor.clone(),
                UserId::new(1),
                MessageId::new(row.user_msg_id),
                crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
            )
            .await
        );
        discord::increment_global_active(&shared, "coldstop_test");
        discord::inflight::save_inflight_state(&row).unwrap();
        actual_fresh_exit(actor.clone(), owner, provider.clone(), true).await;
        let ExitDecision::PolicyClose(proof) = seal_exit(&actor, false, false) else {
            panic!("positive proof required");
        };
        let fin = TurnFinalizer::spawn();
        let key = TurnKey::new(ChannelId::new(channel), row.user_msg_id, generation)
            .with_episode_nonce(row.turn_nonce.as_deref());
        fin.register_start(key, provider, RelayOwnerKind::None, &shared);
        Self {
            _root: None,
            _legacy: legacy,
            shared,
            fin,
            actor,
            row,
            proof,
        }
    }

    fn anchor(&self) -> Option<MessageId> {
        discord::inflight::opt_message_id(self.row.current_msg_id)
    }

    async fn consume(
        &self,
        notice: impl std::future::Future<Output = Result<ReplaceLongMessageOutcome, String>>,
    ) -> bool {
        let close = (&self.proof, self.anchor());
        consume(
            &self.shared,
            &self.fin,
            &self.actor,
            &self.row,
            close,
            notice,
        )
        .await
    }

    fn path(&self) -> std::path::PathBuf {
        discord::inflight::inflight_state_path(
            &discord::inflight::inflight_runtime_root().unwrap(),
            &self.shared.provider,
            self.row.channel_id,
        )
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.path()).ok()
    }

    fn durable(&self) -> Option<InflightTurnState> {
        discord::inflight::load_inflight_state_read_only(&self.shared.provider, self.row.channel_id)
    }

    /// The turn is still held: its actor owns the slot and it is still counted active.
    async fn held(&self) -> bool {
        let slot = self
            .shared
            .mailbox_peek(ChannelId::new(self.row.channel_id));
        let owner = slot.unwrap().snapshot().await.cancel_token;
        owner.is_some_and(|owner| Arc::ptr_eq(&owner, &self.actor))
            && self.shared.restart.global_active.load(Ordering::Relaxed) == 1
    }

    /// What the durable receipt says: `None` without one, else whether its notice is pending.
    fn receipt_pending(&self) -> Option<bool> {
        let receipt = self.durable()?.herdr_before_start_stop?;
        assert!(receipt.supported());
        Some(receipt.notice_pending())
    }
}

#[path = "before_start_stop_policy_tests.rs"]
mod policy;

/// A notice that records being polled and otherwise shows the notice.
async fn recorded(
    polled: &std::sync::atomic::AtomicBool,
) -> Result<ReplaceLongMessageOutcome, String> {
    polled.store(true, Ordering::Release);
    Ok(ReplaceLongMessageOutcome::EditedOriginal)
}

/// Nothing is shown or released before the receipt is durable: a failed write keeps the turn held
/// and its row as it was; the notice runs with the receipt on disk and no inflight lock held.
#[tokio::test(flavor = "current_thread")]
async fn coldstop_receipt_precedes_notice_and_release() {
    for rename in [false, true] {
        let armed = if rename { "rename" } else { "write" };
        let close = Close::open(921, |_| {}).await;
        let before = close.bytes();
        let submitted = test_hooks::submitted();
        let polled = std::sync::atomic::AtomicBool::new(false);
        InflightTurnState::arm_before_start_receipt_fault(921, rename);
        assert!(!close.consume(recorded(&polled)).await, "{armed:?}");
        assert!(
            InflightTurnState::before_start_receipt_faults_consumed(921),
            "{armed:?} ran on the receipt write"
        );
        assert!(!polled.load(Ordering::Acquire), "{armed:?}: nothing shown");
        assert!(close.held().await, "{armed:?}");
        assert_eq!(close.bytes(), before, "{armed:?}");
        assert_eq!(
            test_hooks::submitted(),
            submitted,
            "{armed:?}: nothing submitted"
        );
        let path = close.path();
        let durable = || close.durable().and_then(|row| row.herdr_before_start_stop);
        let notice = async {
            assert!(
                durable().is_some_and(|receipt| receipt.notice_pending()),
                "the receipt is durable before the notice"
            );
            assert!(
                discord::inflight::try_lock_inflight_state_path(&path).is_ok(),
                "no inflight lock spans the notice"
            );
            Ok(ReplaceLongMessageOutcome::EditedOriginal)
        };
        assert!(close.consume(notice).await, "{armed:?}");
        assert_eq!(test_hooks::submitted(), submitted + 1, "{armed:?}");
        assert!(close.durable().is_none());
        assert_eq!(
            close.shared.restart.global_active.load(Ordering::Relaxed),
            0
        );
    }
}

/// Only a shown notice is acked; a failed or partial one keeps the receipt pending and the turn
/// held, and a shown one is acked in the receipt before finalize runs.
#[tokio::test(flavor = "current_thread")]
async fn coldstop_notice_ack_only_after_delivery() {
    let close = Close::open(922, |_| {}).await;
    let submitted = test_hooks::submitted();
    let partial = ReplaceLongMessageOutcome::PartialContinuationFailure {
        sent_chunks: 1,
        total_chunks: 2,
        failed_chunk_index: 1,
        sent_continuation_message_ids: Vec::new(),
        cleanup_errors: Vec::new(),
        error: "second chunk".into(),
    };
    for sent in [Err("send failed".to_string()), Ok(partial)] {
        assert!(!close.consume(async { sent }).await);
        assert_eq!(close.receipt_pending(), Some(true));
        assert!(close.held().await);
        assert_eq!(test_hooks::submitted(), submitted);
    }
    let finalized_on = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = finalized_on.clone();
    test_hooks::observe(Some(Box::new(move |step, _| {
        if step == "before_submit" {
            let durable =
                discord::inflight::load_inflight_state_read_only(&ProviderKind::Claude, 922);
            let receipt = durable.and_then(|row| row.herdr_before_start_stop).unwrap();
            seen.borrow_mut()
                .push(receipt.supported() && !receipt.notice_pending());
        }
    })));
    let fallback = ReplaceLongMessageOutcome::SentFallbackAfterEditFailure {
        edit_error: "gone".into(),
        replacement_anchor: None,
    };
    let settled = close.consume(async { Ok(fallback) }).await;
    test_hooks::observe(None);
    assert!(settled);
    assert_eq!(*finalized_on.borrow(), [true], "acked before the clear");
    assert_eq!(test_hooks::submitted(), submitted + 1);
    assert!(close.durable().is_none());
}
