//! The intake start's replay check on the actual worker entry and exact-retry handoff.

use super::super::provider_dispatch::{
    INPUT_EFFECT_PROBE, INPUT_PROMPT_PROBE, InputEffectProbe, SubmittedPrompt,
};
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::replay_disposition::write::{self, BeginFrom, CanonicalInput, EffectProjection};
use crate::services::discord::admin_host_guard::tests::{Recorder, StatusAnswer, api_child};
use crate::services::discord::replay_policy::activation::test_activation as policy_activation;
use crate::services::discord::replay_policy::live::{RawObservation, Seen};
use crate::services::discord::replay_policy::permit::EffectTarget;
use crate::services::discord::replay_policy::{ExactHandoff, ExactRetry, RetryPermit};
use crate::services::discord::router::intake_dispatch::replay_admission::{
    input_hash, test_activation,
};
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;
use std::time::Duration;

const STALE: &str = "stale-resume";

mod kickoff_tests {
    //! Exercises late start, durable handback and queue views through actual kickoff.

    use super::*;
    use crate::services::cluster::attachment_transfer::uploads::{PendingUploads, Upload};
    use crate::services::cluster::attachment_transfer::{
        self as attachments, AttachmentBundleV1, AttachmentEntryV1, AttachmentMessageIdentity,
    };
    use crate::services::discord::{
        Intervention, queue_dispatch, queue_marker, queue_reactions, queued_placeholders_store,
        runtime_store,
    };
    use crate::services::turn_orchestrator::{
        self, InterventionMode, SourceMessageQueuedGeneration,
    };

    async fn kickoff(
        host: &Host,
        channel: ChannelId,
    ) -> crate::services::discord::IdleQueueKickoffChannelOutcome {
        queue_dispatch::kickoff::kickoff_idle_queue_channel(
            &crate::services::discord::router::IntakeDeps {
                http: &host.api.http,
                cache: None,
                ctx_for_chained_dispatch: None,
                shared: &host.shared,
                token: "input-b-test",
            },
            &ProviderKind::Claude,
            channel,
        )
        .await
    }

}

mod worker_entry_tests {
    //! Exercises worker admission and delivery custody through the actual executor.

    use super::*;
    use crate::db::intake_outbox::{InsertPendingPayload, insert_pending};
    use crate::services::cluster::intake_worker::{run_intake_worker_tick, test_executor};
    use crate::services::discord::health::owner_runtime_for_tests;

    const WORKER: &str = "input-b-worker";
    const BODY: &str = "keep the complete worker input";

    fn child(test: &str) -> bool {
        const CHILD: &str = "ADK_INPUT_B_WORKER_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stderr}\n{stdout}"
        );
        false
    }

    async fn worker_host(
        channels: &[ChannelId],
    ) -> (Host, Arc<crate::services::discord::health::HealthRegistry>) {
        let (registry, _) = owner_runtime_for_tests::registered("claude").await;
        let mut host = host(channels).await;
        Arc::get_mut(&mut host.shared).unwrap().health_registry = (&registry).into();
        host.shared
            .http
            .cached_bot_token
            .set("test-token".into())
            .unwrap();
        host.shared.settings.write().await.allowed_channel_ids =
            channels.iter().map(|id| id.get()).collect();
        registry
            .register("claude".into(), host.shared.clone())
            .await;
        for channel in channels {
            sqlx::query("INSERT INTO agents (id,name,provider,discord_channel_id) VALUES ($1,'Test','claude',$2)")
                .bind(format!("input-b-{channel}"))
                .bind(channel.to_string())
                .execute(&host.pool).await.unwrap();
        }
        (host, registry)
    }

    async fn attachment(host: &Host, channel: ChannelId, message: u64) -> serde_json::Value {
        use crate::services::cluster::attachment_transfer::{
            self as transfer, AttachmentBundleV1, AttachmentEntryV1, AttachmentMessageIdentity,
        };
        let identity = AttachmentMessageIdentity {
            provider: "claude".into(),
            channel_id: channel.to_string(),
            user_msg_id: message.to_string(),
        };
        let bytes = b"keep all attachment bytes".to_vec();
        let bundle = AttachmentBundleV1 {
            version: transfer::ATTACHMENT_BUNDLE_V1,
            identity: identity.clone(),
            source_attachment_count: 1,
            entries: vec![AttachmentEntryV1 {
                filename: "worker-input.txt".into(),
                sha256: transfer::attachment_sha256_hex(&bytes),
                bytes,
            }],
        };
        let validated = transfer::validate_attachment_bundle_v1(bundle, &identity).unwrap();
        let reference = transfer::store::put(&host.pool, &validated).await.unwrap();
        serde_json::json!([reference])
    }

    async fn delivery(
        host: &Host,
        channel: ChannelId,
        message: u64,
        sources: Option<Vec<String>>,
    ) -> (i64, serde_json::Value) {
        let refs = attachment(host, channel, message).await;
        let payload = InsertPendingPayload {
            target_instance_id: WORKER.into(),
            forwarded_by_instance_id: "input-b-leader".into(),
            required_labels: serde_json::json!([]),
            execution_requirements: serde_json::json!({}),
            attachment_refs: refs.clone(),
            channel_id: channel.to_string(),
            user_msg_id: message.to_string(),
            replay_source_message_ids: None,
            request_owner_id: "7".into(),
            request_owner_name: Some("owner".into()),
            user_text: BODY.into(),
            reply_context: Some("keep reply context".into()),
            has_reply_boundary: true,
            dm_hint: Some(false),
            turn_kind: "foreground".into(),
            merge_consecutive: false,
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            preserve_on_cancel: true,
            agent_id: format!("input-b-{channel}"),
            provider: "claude".into(),
        };
        let id = insert_pending(&host.pool, &payload, 1, None).await.unwrap();
        // Seed SQL directly to cover rows written by older delivery producers.
        sqlx::query("UPDATE intake_outbox SET replay_source_message_ids=$2 WHERE id=$1")
            .bind(id)
            .bind(sources)
            .execute(&host.pool)
            .await
            .unwrap();
        (id, refs)
    }

    async fn tick(host: &Host, channel: ChannelId, owner: &str) -> Option<SubmittedPrompt> {
        let (result, submitted) = start(
            channel,
            run_intake_worker_tick(
                &host.pool,
                &host.shared,
                WORKER,
                "claude",
                owner,
                &|| false,
                crate::krx_services_tests::intake_worker_executor_tests::PORT,
            ),
        )
        .await;
        result.unwrap();
        submitted.map(|(prompt, release)| {
            if !crate::services::discord::router::checkpoint_waits_for_admission(channel) {
                let state = crate::services::discord::inflight::load_inflight_state_read_only(
                    &ProviderKind::Claude,
                    channel.get(),
                )
                .expect("actual dormant provider has its inflight payload");
                assert!(
                    state.source_message_ids.is_empty(),
                    "dormant hydration keeps the legacy source payload"
                );
            }
            let _ = release.send(());
            prompt
        })
    }

    async fn assert_custody(
        host: &Host,
        id: i64,
        sources: Option<Vec<String>>,
        refs: serde_json::Value,
    ) {
        let row: (
            String,
            bool,
            String,
            Option<Vec<String>>,
            serde_json::Value,
            Option<String>,
            i32,
        ) = sqlx::query_as(
            "SELECT status::TEXT, completed_at IS NULL, user_text, replay_source_message_ids,
                    attachment_refs, reply_context, attempt_no FROM intake_outbox WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&host.pool)
        .await
        .unwrap();
        assert!(
            ![
                "pending",
                "done",
                "failed_post_accept",
                "failed_pre_accept",
                "dispatched"
            ]
            .contains(&row.0.as_str()),
            "an unstarted replay-blocked delivery stays held: {row:?}"
        );
        assert!(
            row.1,
            "an unstarted replay-blocked delivery is not completed: {row:?}"
        );
        assert_eq!(
            (row.2, row.3, row.4, row.5, row.6),
            (
                BODY.into(),
                sources,
                refs,
                Some("keep reply context".into()),
                1
            )
        );
        let children: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id=$1")
                .bind(id)
                .fetch_one(&host.pool)
                .await
                .unwrap();
        assert_eq!(
            children, 0,
            "no retry child disguises the original delivery custody"
        );
        let channel: String =
            sqlx::query_scalar("SELECT channel_id FROM intake_outbox WHERE id=$1")
                .bind(id)
                .fetch_one(&host.pool)
                .await
                .unwrap();
        let queued = host
            .shared
            .mailbox(ChannelId::new(channel.parse().unwrap()))
            .snapshot()
            .await;
        assert!(
            queued.intervention_queue.is_empty(),
            "the original delivery is custody; no duplicate mailbox requeue"
        );
    }

    async fn waiting_for_registration(pool: &sqlx::PgPool, expected: i64) {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM pg_stat_activity
                      WHERE datname=current_database() AND wait_event_type='Lock'
                        AND wait_event='advisory' AND query LIKE '%pg_advisory_xact_lock(6008%'",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                if waiting == expected {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the actual entry must wait at the same canonical registration lock");
    }

    #[test]
    fn b_actual_leader_begin_races_spawned_worker_and_loser_keeps_delivery_custody_pg() {
        if !child(concat!(
            "services::discord::router::message_handler::intake_turn::replay_start_tests::worker_entry_tests::",
            "b_actual_leader_begin_races_spawned_worker_and_loser_keeps_delivery_custody_pg"
        )) {
            return;
        }
        crate::services::discord::admin_host_guard::tests::intake_replay_rt().block_on(Box::pin(async {
            use crate::services::discord::router::intake_dispatch::{
                IntakeAdmission,IntakeOrigin,IntakeSubmission,admit_text_intake,finish_text_intake_admission,
            };
            use crate::services::cluster::attachment_transfer::uploads::{BundleRef,Upload};
            use super::super::super::provider_dispatch::CLAUDE_LEGACY_PROBE;

            let channel = ChannelId::new(6_008_812);
            let message = 6_008_912;
            let sources = Some(vec![message.to_string(),(message+1).to_string()]);
            let key = format!("discord:claude:{channel}:{message}");
            let (host,_registry) = worker_host(&[channel]).await;
            let _rest = crate::services::discord::shared_state::test_rest::install(host.api.http.clone());
            let _mode = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "ADK_INTAKE_ROUTING_MODE",std::ffi::OsStr::new("disabled"),
            );
            let _active = policy_activation::activate(channel.get());
            let (id,refs) = delivery(&host,channel,message,sources.clone()).await;

            // Separate runtime claims make the database boundary prove single start, not a mailbox race.
            let mut leader = crate::services::discord::make_shared_data_for_tests_with_storage(Some(host.pool.clone()));
            Arc::get_mut(&mut leader).unwrap().api_port = host.api.port;
            crate::services::discord::host_defer_gate::tests::map_channel(&leader,channel,"").await;
            {
                let mut core = leader.core.lock().await;
                let session = core.sessions.get_mut(&channel).unwrap();
                session.channel_name = Some(format!("replay-start-{channel}"));
                session.current_path = Some(host._workspace.path().display().to_string());
                session.session_id = Some(STALE.into());
            }
            let bundle_refs: Vec<BundleRef> = serde_json::from_value(refs.clone()).unwrap();
            let mut leader_request = request(channel,message,BODY);
            leader_request.reply_context = Some("keep reply context".into());
            leader_request.has_reply_boundary = true;
            leader_request.preserve_on_cancel = true;
            let submission = IntakeSubmission {
                provider:ProviderKind::Claude,request:leader_request,origin:IntakeOrigin::LiveMessage,
                preserve_on_cancel:true,has_nonportable_uploads:false,attachments:Vec::new(),
                preloaded_uploads:bundle_refs.into_iter().map(Upload::Bundle).collect(),
                owner: None,
            };
            let deps = IntakeDeps { http:&host.api.http,cache:None,ctx_for_chained_dispatch:None,shared:&leader,token:"test-token" };

            let mut blocker = host.pool.begin().await.unwrap();
            sqlx::query("SELECT pg_advisory_xact_lock(6008,hashtext($1))")
                .bind(&key).execute(&mut *blocker).await.unwrap();
            let (spawned,at_spawn) = tokio::sync::oneshot::channel();
            let (release_worker,continue_worker) = tokio::sync::oneshot::channel();
            let (mut spawned,mut continue_worker) = (Some(spawned),Some(continue_worker));
            let _hook = test_executor::hook(Box::new(move |checkpoint| {
                let pause = (checkpoint == test_executor::Checkpoint::Spawned)
                    .then(|| (spawned.take().unwrap(),continue_worker.take().unwrap()));
                Box::pin(async move {
                    if let Some((spawned,continue_worker)) = pause {
                        spawned.send(()).unwrap();
                        continue_worker.await.unwrap();
                    }
                })
            }));

            // The first probe returns before any external driver. A mutant's second dispatch hits this
            // sentinel, so even a duplicate start cannot escape to a real CLI/TUI process.
            let additional = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let duplicate = additional.clone();
            *CLAUDE_LEGACY_PROBE.lock().unwrap() = Some((channel.get(),Box::new(move || {
                duplicate.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                Err("duplicate provider dispatch sentinel".into())
            })));
            let (capture,prompt) = tokio::sync::oneshot::channel();
            *INPUT_PROMPT_PROBE.lock().unwrap() = Some((channel.get(),capture));
            let (entered,provider_entered) = tokio::sync::oneshot::channel();
            let (release_provider,provider_release) = std::sync::mpsc::channel();
            *INPUT_EFFECT_PROBE.lock().unwrap() = Some(InputEffectProbe {
                channel:channel.get(),entered,release:provider_release,terminal_before_release:false,
            });
            let (completed,bridge_completed) = tokio::sync::oneshot::channel();
            *crate::services::discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE.lock().unwrap()
                = Some((channel,completed));

            let worker = Box::pin(run_intake_worker_tick(&host.pool,&host.shared,WORKER,"claude","race-worker",&|| false, crate::krx_services_tests::intake_worker_executor_tests::PORT));
            let leader_entry = Box::pin(async {
                at_spawn.await.unwrap();
                let admitted = admit_text_intake(&deps,&submission).await;
                assert!(matches!(&admitted,IntakeAdmission::Local(_)),"the actual leader entry must admit fresh input before beginning: {admitted:?}");
                finish_text_intake_admission(&deps,admitted,submission).await
            });
            let unlock = async {
                // Leader reaches fresh registration first. Worker then enters while the receipt is
                // still absent, and both block before any committed begin or saved inflight owner.
                waiting_for_registration(&host.pool,1).await;
                release_worker.send(()).unwrap();
                waiting_for_registration(&host.pool,2).await;
                let row: (String,bool) = sqlx::query_as("SELECT status::TEXT,completed_at IS NULL FROM intake_outbox WHERE id=$1")
                    .bind(id).fetch_one(&host.pool).await.unwrap();
                assert_eq!(row,("spawned".into(),true));
                blocker.commit().await.unwrap();
            };
            let (worker_result,leader_result,()) = tokio::time::timeout(Duration::from_secs(60),async {
                tokio::join!(worker,leader_entry,unlock)
            }).await.unwrap();
            worker_result.unwrap();
            leader_result.unwrap();
            tokio::time::timeout(Duration::from_secs(10),provider_entered).await.unwrap().unwrap();
            let _submitted = tokio::time::timeout(Duration::from_secs(10),prompt).await.unwrap().unwrap();
            // Registration releases its advisory lock before the separate begin transaction. Either
            // contender can win begin; the still-live inflight row is the observed winner's identity.
            let active = crate::services::discord::inflight::load_inflight_state(&ProviderKind::Claude,channel.get())
                .expect("the provider is held before terminal output so its inflight identity is still live");
            assert!(active.intake_outbox_id().is_none() || active.intake_outbox_id() == Some(id));
            let worker_won = active.intake_outbox_id() == Some(id);
            assert_eq!(additional.load(std::sync::atomic::Ordering::SeqCst),0,"a second fresh preflight cannot issue another provider start permit");
            let stored: Vec<(String,String,Vec<String>)> = sqlx::query_as(
                "SELECT replay_disposition,replay_episode_nonce,replay_source_message_ids FROM intake_outbox WHERE replay_request_key=$1",
            ).bind(&key).fetch_all(&host.pool).await.unwrap();
            assert_eq!(stored.len(),1,"concurrent actual entries share one canonical receipt");
            assert_eq!(stored[0].0,"started_unclassified");
            assert!(!stored[0].1.is_empty());
            assert_eq!(stored[0].2,sources.clone().unwrap());
            if worker_won {
                let row: (String,bool,String,Option<Vec<String>>,serde_json::Value) = sqlx::query_as(
                    "SELECT status::TEXT,completed_at IS NOT NULL,user_text,replay_source_message_ids,attachment_refs FROM intake_outbox WHERE id=$1",
                ).bind(id).fetch_one(&host.pool).await.unwrap();
                assert_eq!(row,("done".into(),true,BODY.into(),sources.clone(),refs.clone()),"the worker winner performed the actual provider dispatch");
                let children: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id=$1")
                    .bind(id).fetch_one(&host.pool).await.unwrap();
                assert_eq!(children,0);
            } else {
                assert_custody(&host,id,sources.clone(),refs.clone()).await;
            }
            let _=release_provider.send(());
            tokio::time::timeout(Duration::from_secs(20),bridge_completed).await.unwrap().unwrap();
            assert_eq!(additional.load(std::sync::atomic::Ordering::SeqCst),0);
            CLAUDE_LEGACY_PROBE.lock().unwrap().take();
            drop(_hook);
            assert!(tick(&host,channel,"replacement-owner").await.is_none());
            if !worker_won { assert_custody(&host,id,sources,refs).await; }
            host.pool.close().await;
            host.db.drop().await;
        }));
    }
}

struct Host {
    api: Recorder,
    shared: Arc<SharedData>,
    pool: sqlx::PgPool,
    db: TestPostgresDb,
    _workspace: tempfile::TempDir,
    _root: crate::config::TestRuntimeRootGuard,
}

async fn host(channels: &[ChannelId]) -> Host {
    host_with(channels, Arc::new(|_: &axum::http::Method, _: &str| None)).await
}

/// How the runtime API stand-in answers one request ahead of its default body.
type Answer = Arc<dyn Fn(&axum::http::Method, &str) -> Option<serde_json::Value> + Send + Sync>;

async fn host_with(channels: &[ChannelId], answer: Answer) -> Host {
    let api = Recorder::start_with(answer).await;
    host_using(channels, api).await
}

async fn host_using(channels: &[ChannelId], api: Recorder) -> Host {
    let root = crate::config::TestRuntimeRootGuard::new();
    let boot = serde_json::from_value(serde_json::json!({"server": {}, "agents": [], "providers": {"claude": {"runtime": "pipe"}}})).unwrap();
    crate::services::tui_o::channel_policy::install(&boot).unwrap();
    crate::services::provider_hosting::install_provider_hosting_config(&boot);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::services::discord::internal_api::init(api.port, None);
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    Arc::get_mut(&mut shared).unwrap().api_port = api.port;
    let workspace = tempfile::tempdir().unwrap();
    for &channel in channels {
        crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "").await;
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.channel_name = Some(format!("replay-start-{channel}"));
        session.current_path = Some(workspace.path().display().to_string());
        session.session_id = Some(STALE.into());
    }
    Host {
        api,
        shared,
        pool,
        db,
        _workspace: workspace,
        _root: root,
    }
}

fn request(channel: ChannelId, message: u64, text: &str) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: None,
        channel_id: channel,
        user_msg_id: MessageId::new(message),
        source_message_ids: vec![MessageId::new(message + 1)],
        busy_followup_retry_user_msg_id: MessageId::new(message),
        request_owner: UserId::new(7),
        request_owner_name: "owner".into(),
        user_text: text.into(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: TurnKind::Foreground,
        preserve_on_cancel: false,
    }
}

/// Runs `entry`; returns what the provider received and the sender that releases it, or `None`
/// when nothing reached the provider.
async fn start<T>(
    channel: ChannelId,
    entry: impl std::future::Future<Output = T>,
) -> (T, Option<(SubmittedPrompt, std::sync::mpsc::Sender<()>)>) {
    start_with_terminal_timing(channel, entry, true).await
}

async fn start_with_terminal_timing<T>(
    channel: ChannelId,
    entry: impl std::future::Future<Output = T>,
    terminal_before_release: bool,
) -> (T, Option<(SubmittedPrompt, std::sync::mpsc::Sender<()>)>) {
    let (capture, prompt) = tokio::sync::oneshot::channel();
    *INPUT_PROMPT_PROBE.lock().unwrap() = Some((channel.get(), capture));
    let (entered, _entered) = tokio::sync::oneshot::channel();
    let (release_provider, release) = std::sync::mpsc::channel();
    *INPUT_EFFECT_PROBE.lock().unwrap() = Some(InputEffectProbe {
        channel: channel.get(),
        entered,
        release,
        terminal_before_release,
    });
    let output = tokio::time::timeout(Duration::from_secs(60), entry)
        .await
        .unwrap();
    let submitted = tokio::time::timeout(Duration::from_secs(3), prompt).await;
    INPUT_PROMPT_PROBE.lock().unwrap().take();
    let started = submitted.ok().and_then(Result::ok);
    if started.is_none() {
        INPUT_EFFECT_PROBE.lock().unwrap().take();
    }
    (output, started.map(|prompt| (prompt, release_provider)))
}

struct PausedIntake {
    prompt: SubmittedPrompt,
    release: std::sync::mpsc::Sender<()>,
    completed: tokio::sync::oneshot::Receiver<()>,
}

impl PausedIntake {
}

/// The receipt stored under the Discord request key, and its current attempt and projection.
async fn receipt(host: &Host, channel: ChannelId, message: u64) -> Option<(i64, String, String)> {
    let key = format!("discord:claude:{channel}:{message}");
    sqlx::query_as(
        "SELECT id, replay_disposition, replay_episode_nonce FROM intake_outbox
          WHERE replay_request_key = $1",
    )
    .bind(key)
    .fetch_optional(&host.pool)
    .await
    .unwrap()
}

/// A started receipt of `key` over `sources`, its attempt and nonce, as an earlier start left it.
async fn started(
    host: &Host,
    key: String,
    channel: ChannelId,
    sources: Vec<String>,
    text: &str,
) -> (write::ExactAttempt, String) {
    let input = CanonicalInput {
        request_key: key,
        provider: "claude".into(),
        channel: channel.to_string(),
        sources,
        original_text: text.into(),
        owner_id: "7".into(),
        agent_id: String::new(),
        attachments: serde_json::json!([]),
        reply_context: RetryPromptContext::raw(None).requeue(),
        provenance: "new_input",
    };
    let receipt = write::register_or_reuse(&host.pool, &input, "node-a")
        .await
        .unwrap();
    let nonce = receipt.episode_nonce.unwrap();
    let binding = serde_json::json!({});
    let effect = EffectProjection {
        effect_target: "earlier-start",
        input_hash: "earlier",
        binding: &binding,
    };
    let from = BeginFrom::Registered { nonce: &nonce };
    let ack = write::begin(&host.pool, receipt.id, from, &effect, "incarnation-a").await;
    (ack.unwrap().into_parts().0, nonce)
}

