use super::*;
use crate::services::discord::router::intake_dispatch::{
    self as intake, IntakeAdmission, QueuedAdmissionDisposition,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::turn_orchestrator::QueuePersistenceContext;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::atomic::Ordering;

struct Fixture {
    shared: Arc<SharedData>,
    http: Arc<serenity::Http>,
    state: discord_mock::DiscordMockState,
    server: tokio::task::JoinHandle<()>,
    _config: crate::config::TestEnvVarGuard,
    _routing: crate::config::TestEnvVarGuard,
    _env: crate::config::TestEnvVarGuard,
    root: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new(mode: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            mode.as_ref(),
        );
        let config_path = root.path().join("isolated.yaml");
        std::fs::write(&config_path, "server: {}\n").unwrap();
        let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &config_path,
        );
        let state = discord_mock::DiscordMockState::new();
        let (proxy, _gateway, server) = discord_mock::start(state.clone()).await;
        let http = Arc::new(
            serenity::HttpBuilder::new("isolated-admission-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        Self {
            shared: crate::services::discord::make_shared_data_for_tests(),
            http,
            state,
            server,
            _config: config,
            _routing: routing,
            _env: env,
            root,
        }
    }
    fn deps(&self) -> IntakeDeps<'_> {
        IntakeDeps {
            http: &self.http,
            shared: &self.shared,
            token: "isolated-admission-token",
            cache: None,
            ctx_for_chained_dispatch: None,
        }
    }
    fn hold(&self) -> Hold {
        Hold {
            key: ConsentKey {
                node: "node".into(),
                user: 1,
                socket: "/adk/herdr/agentdesk.sock".into(),
                named_session: "agentdesk".into(),
                config: self.root.path().join("personal.toml"),
                target: self.root.path().join("personal.toml"),
            },
            preview: Preview {
                revision: 1,
                witness: crate::services::session_host::ServerWitness::for_test(7),
                target_hash: [1; 32],
                chain_hash: [2; 32],
                checker_hash: [3; 32],
            },
            owner: 1,
            bot: 2,
            unreleased: Vec::new(),
        }
    }
    fn disk(&self) -> Vec<crate::services::turn_orchestrator::Intervention> {
        crate::services::turn_orchestrator::load_channel_pending_queue_checked(
            &ProviderKind::Claude,
            &self.shared.token_hash,
            ChannelId::new(discord_mock::CHANNEL_ID),
        )
        .unwrap()
        .0
    }
}
fn request(id: u64) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: None,
        channel_id: ChannelId::new(discord_mock::CHANNEL_ID),
        user_msg_id: MessageId::new(id),
        source_message_ids: vec![MessageId::new(id)],
        busy_followup_retry_user_msg_id: MessageId::new(id),
        request_owner: UserId::new(1),
        request_owner_name: "owner".into(),
        user_text: format!("expanded prompt {id}"),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: Some("original reply".into()),
        has_reply_boundary: true,
        dm_hint: None,
        turn_kind: crate::services::discord::TurnKind::Foreground,
        preserve_on_cancel: true,
    }
}
fn submission(id: u64, origin: IntakeOrigin) -> IntakeSubmission {
    IntakeSubmission {
        provider: ProviderKind::Claude,
        request: request(id),
        origin,
        preserve_on_cancel: true,
        has_nonportable_uploads: false,
        attachments: Vec::new(),
        preloaded_uploads: Vec::new(),
        owner: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn consent_persistence_failure_retains_live_payload_without_success_or_card() {
    let f = Fixture::new("disabled").await;
    let _boot = session_hosts::force_for_test(Some("node"), &[(discord_mock::CHANNEL_ID, "node")])
        .with_mode(EndpointMode::UserDefault);
    let directory = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude");
    std::fs::create_dir_all(&directory).unwrap();
    let obstacle = directory.join(&f.shared.token_hash);
    std::fs::write(&obstacle, b"fixture blocks queue directory").unwrap();
    let checkpoints = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let saved = checkpoints.clone();
    let result = intake::dispatch_live_text_intake(
        &f.deps(),
        submission(8_916_060, IntakeOrigin::SlashSkill),
        move || {
            saved.fetch_add(1, Ordering::SeqCst);
        },
    )
    .await;
    assert!(
        result.is_err(),
        "consent_failed_persistence_never_reports_custody_success_contract"
    );
    assert!(
        !f.root.path().join("runtime/herdr_policy").exists(),
        "consent_failed_persistence_records_zero_refs_contract"
    );
    assert_eq!(
        f.state.local_note_posts.load(Ordering::SeqCst),
        0,
        "consent_failed_persistence_sends_zero_cards_contract"
    );
    let snapshot = f
        .shared
        .mailbox(ChannelId::new(discord_mock::CHANNEL_ID))
        .try_snapshot()
        .await
        .unwrap();
    assert_eq!(
        checkpoints.load(Ordering::SeqCst),
        0,
        "consent_failed_persistence_keeps_discord_source_unread_contract"
    );
    assert!(
        snapshot.intervention_queue.is_empty(),
        "existing queue rolls back a failed durable enqueue"
    );
    std::fs::remove_file(obstacle).unwrap();
    let replayed = hold_live(
        &f.deps(),
        submission(8_916_060, IntakeOrigin::SlashSkill),
        Ok(f.hold()),
    )
    .await;
    assert!(
        replayed.is_ok(),
        "unread source retries after custody repair: {replayed:?}"
    );
    let disk = f.disk();
    assert_eq!(disk.len(), 1, "unread source is durably replayed once");
    assert_eq!(
        (disk[0].message_id.get(), disk[0].text.as_str()),
        (8_916_060, "expanded prompt 8916060"),
        "consent_failed_persistence_retains_original_replay_payload_contract"
    );
}

type Preflight = Box<dyn FnMut(&IntakeSubmission) -> futures::future::BoxFuture<'static, ()>>;
type Local = Box<
    dyn FnMut(
        &IntakeSubmission,
    ) -> Result<crate::services::cluster::intake_turn::IntakeExecution, Error>,
>;
thread_local! {
    static PREFLIGHT: std::cell::RefCell<Option<Preflight>> = const { std::cell::RefCell::new(None) };
    static FINAL: std::cell::RefCell<Option<Local>> = const { std::cell::RefCell::new(None) };
}
struct Hooks;
impl Drop for Hooks {
    fn drop(&mut self) {
        PREFLIGHT.with(|slot| *slot.borrow_mut() = None);
        FINAL.with(|slot| *slot.borrow_mut() = None);
    }
}
pub(in crate::services::discord::router) async fn after_preflight(submission: &IntakeSubmission) {
    let future = PREFLIGHT.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|callback| callback(submission))
    });
    if let Some(future) = future {
        future.await;
    }
}
pub(in crate::services::discord::router) fn final_local(
    submission: &IntakeSubmission,
) -> Option<Result<crate::services::cluster::intake_turn::IntakeExecution, Error>> {
    FINAL.with(|slot| {
        slot.borrow_mut()
            .as_mut()
            .map(|callback| callback(submission))
    })
}
async fn seed_ready_row(pool: &sqlx::PgPool, shared: &SharedData, channel: u64) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedOwner, SourceRef,
    };
    let channel = channel.to_string();
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: shared.token_hash.clone(),
        channel_id: channel.clone(),
        logical_key: "consent-fixture-session".into(),
        owner_node: "node".into(),
        runtime_root: "/fixture/runtime".into(),
    };
    let record = HostedExecution::pending(
        owner.clone(),
        "known-incarnation".into(),
        SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: channel.clone(),
            provider: "claude".into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: "known-incarnation".into(),
            initial_source: None,
            baseline_event_seq: None,
        },
    );
    sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4)")
        .bind(&owner.logical_key).bind(&shared.token_hash).bind(channel).bind(serde_json::to_value(record).unwrap())
        .execute(pool).await.unwrap();
}
fn applied(consent: &Consent) -> Consent {
    let reserved = store().reserve_card_for_test(consent, now()).unwrap();
    let bound = store().bind_card_for_test(&reserved, 8_916_999).unwrap();
    let accepted = store()
        .decide_for_test(&bound, bound.owner, true, now())
        .unwrap();
    store()
        .record_apply_for_test(
            &accepted,
            consent::ApplyResult {
                before: Some([1; 32]),
                after: Some([2; 32]),
                backup: None,
                detail: None,
            },
        )
        .unwrap()
}

// Only the final provider executor is fake: real receipt, sidecar, queue take, admission and finish run.
#[tokio::test(flavor = "current_thread")]
async fn actual_fifo_receipt_release_readmits_once_then_uses_one_start_and_followup_pg() {
    use consent::settlement::{CustodySink, SettlementKey};
    let mut f = Fixture::new("disabled").await;
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    f.shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let _boot = session_hosts::force_for_test(Some("node"), &[(discord_mock::CHANNEL_ID, "node")])
        .with_mode(EndpointMode::UserDefault);
    seed_ready_row(&pool, &f.shared, discord_mock::CHANNEL_ID).await;
    for id in [8_916_070, 8_916_071] {
        let mut input = submission(id, IntakeOrigin::SlashSkill);
        input
            .preloaded_uploads
            .push(format!("original-{id}").into());
        assert!(hold_live(&f.deps(), input, Ok(f.hold())).await.is_ok());
    }
    let before = f.disk();
    let receipt = applied(&store().load_all().unwrap().remove(0));
    let mut sink =
        custody::LiveSink::new(f.shared.clone(), ProviderKind::Claude, &receipt.key).unwrap();
    let intents = receipt.releasable_intents();
    assert_eq!(intents.len(), 2);
    for intent in &intents {
        let key = SettlementKey {
            nonce: receipt.nonce.clone(),
            store: intent.store.clone(),
            id: intent.id.clone(),
        };
        assert!(
            sink.release(&key, intent).await.is_ok(),
            "actual_fifo_receipt_before_release_contract"
        );
        assert!(
            sink.release(&key, intent).await.is_ok(),
            "actual_fifo_release_replay_contract"
        );
    }
    let runs = Arc::new(std::sync::Mutex::new(Vec::<(u64, &'static str)>::new()));
    let observed = runs.clone();
    FINAL.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |input| {
            let mut runs = observed.lock().unwrap();
            let effect = if runs.is_empty() { "start" } else { "followup" };
            assert_eq!(
                input.preloaded_uploads,
                vec![
                    crate::services::cluster::attachment_transfer::uploads::Upload::from(format!(
                        "original-{}",
                        input.request.user_msg_id.get()
                    ))
                ],
                "actual_fifo_final_upload_preserved_contract"
            );
            runs.push((input.request.user_msg_id.get(), effect));
            Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed)
        }))
    });
    let _hooks = Hooks;
    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    for expected in &before {
        let taken = f
            .shared
            .mailbox(channel)
            .take_next_soft(QueuePersistenceContext::new(
                &ProviderKind::Claude,
                &f.shared.token_hash,
                None,
            ))
            .await;
        assert!(
            taken.intervention.is_some() && taken.dispatch_lease.is_some(),
            "actual_fifo_lease_preserved_contract"
        );
        let item = taken.intervention.as_ref().unwrap();
        assert_eq!(
            item.message_id, expected.message_id,
            "actual_fifo_take_order_contract"
        );
        assert_eq!(
            item.source_message_queued_generations()
                .into_iter()
                .map(|source| (
                    source.message_id,
                    source.queued_generation,
                    source.enqueued_at_epoch_us,
                    source.preserve_on_cancel,
                    source.route,
                    source.origin,
                ))
                .collect::<Vec<_>>(),
            expected
                .source_message_queued_generations()
                .into_iter()
                .map(|source| (
                    source.message_id,
                    source.queued_generation,
                    source.enqueued_at_epoch_us,
                    source.preserve_on_cancel,
                    source.route,
                    source.origin,
                ))
                .collect::<Vec<_>>(),
            "actual_fifo_origin_preserved_before_readmission_contract"
        );
        let admitted = intake::admit_queued_intake(
            &f.deps(),
            ProviderKind::Claude,
            channel,
            item,
            item.author_id,
            "owner".into(),
            false,
            false,
            "actual-consent-fifo",
            taken.dispatch_lease.clone(),
        )
        .await;
        assert!(
            matches!(admitted, QueuedAdmissionDisposition::Admitted(_)),
            "actual_fifo_released_head_readmitted_contract"
        );
        let QueuedAdmissionDisposition::Admitted(admitted) = admitted else {
            unreachable!()
        };
        let outcome = intake::finish_admitted_queued_intake(&f.deps(), admitted).await;
        assert!(
            matches!(
                outcome,
                Ok(crate::services::cluster::intake_turn::IntakeExecution::Executed)
            ),
            "actual_fifo_readmitted_final_executor_contract: {outcome:?}"
        );
        let settled = crate::services::discord::mailbox_abandon_pending_dispatch(
            &f.shared,
            &ProviderKind::Claude,
            channel,
            item.message_id,
        )
        .await;
        assert!(settled, "actual_fifo_executor_settlement_durable_contract");
    }
    assert_eq!(
        *runs.lock().unwrap(),
        vec![(8_916_070, "start"), (8_916_071, "followup")],
        "actual_fifo_one_start_then_one_followup_contract"
    );
    for intent in &intents {
        let key = SettlementKey {
            nonce: "later-generation".into(),
            store: intent.store.clone(),
            id: intent.id.clone(),
        };
        assert!(
            sink.release(&key, intent).await.is_ok(),
            "actual_fifo_later_nonce_release_idempotent_contract"
        );
        assert!(
            sink.wake(&key, intent).await.is_ok(),
            "actual_fifo_post_execution_wake_idempotent_contract"
        );
    }
    assert!(
        f.disk().is_empty(),
        "actual_fifo_replay_never_recreates_queue_payload_contract"
    );
    assert_eq!(
        runs.lock().unwrap().len(),
        2,
        "actual_fifo_no_replay_duplicate_executor_contract"
    );
    pool.close().await;
    db.drop().await;
}

pub(in crate::services::discord::router) fn install_final_local_probe(
    callback: impl FnMut(
        &IntakeSubmission,
    ) -> Result<crate::services::cluster::intake_turn::IntakeExecution, Error>
    + 'static,
) -> impl Drop {
    assert!(
        FINAL
            .with(|slot| slot.borrow_mut().replace(Box::new(callback)))
            .is_none()
    );
    Hooks
}

struct BootPreflightProbe;
impl Drop for BootPreflightProbe {
    fn drop(&mut self) {
        PREFLIGHT.with(|slot| *slot.borrow_mut() = None);
    }
}

pub(in crate::services::discord::router) fn install_boot_preflight_pause(
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Semaphore>,
) -> impl Drop {
    let mut first = true;
    let hook: Preflight = Box::new(move |_| {
        let pause = std::mem::take(&mut first);
        let (entered, release) = (entered.clone(), release.clone());
        Box::pin(async move {
            if pause {
                entered.notify_one();
                release.acquire_owned().await.unwrap().forget();
            }
        })
    });
    assert!(
        PREFLIGHT
            .with(|slot| slot.borrow_mut().replace(hook))
            .is_none()
    );
    BootPreflightProbe
}

struct FinalOverride(Option<Local>);
impl Drop for FinalOverride {
    fn drop(&mut self) {
        FINAL.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

pub(in crate::services::discord::router) fn override_final_local_probe(
    callback: impl FnMut(
        &IntakeSubmission,
    ) -> Result<crate::services::cluster::intake_turn::IntakeExecution, Error>
    + 'static,
) -> impl Drop {
    FinalOverride(FINAL.with(|slot| slot.borrow_mut().replace(Box::new(callback))))
}
