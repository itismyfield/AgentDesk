//! A session-less turn-mode channel on a host that also runs unrelated tmux sessions.

use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
use crate::domain::human_input::HumanInputDelivery;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::settled_owner_observation;
use crate::services::discord::health::{
    HealthRegistry, deliver_human_input, external_turn_hold_for_start, start_without_gateway,
};
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::queue_io::human_input::HumanInputRequest;
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::turn_presence::activity::unbound::live::{
    Snapshot, Stamp, marker_path, read,
};
use crate::services::discord::turn_presence::activity::unbound::{Origin, Scope};
use crate::services::discord::turn_presence::activity::{
    Activity, LivePorts, Observed, Watch, observed,
};
use crate::services::discord::{SharedData, adk_session, inflight};
use crate::services::platform::tmux::session_inventory::{EmptyReason, Inventory};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::turn_orchestrator::{Intervention, InterventionMode, QueuePersistenceContext};
use poise::serenity_prelude::ChannelId;
use poise::serenity_prelude::{MessageId, UserId};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const MANUAL: &str = "claude";
const ROUTINE: &str = "AgentDesk-claude-routine-brief---counsel";
const STRAY: &str = "AgentDesk-claude-stray";
const THREAD: u64 = 69_183_950;

/// Real tmux sessions on the rig's private socket, which is never the host's own server.
struct HostSessions {
    socket: PathBuf,
    _namespace: crate::services::platform::tmux::session_inventory::test_support::ChannelNamespace,
}
impl HostSessions {
    async fn new(rig: &Rig) -> Self {
        let namespace =
            crate::services::platform::tmux::session_inventory::test_support::ChannelNamespace::new(
                rig.channel.get(),
                rig.root.path().join("host.sock"),
            );
        let watch = Arc::new(Mutex::new(Watch::default()));
        let (_, stamp) = settled_owner_observation(
            "A2_STABLE_OBSERVATION superseded_retries",
            || {
                read(
                    &rig.shared,
                    &ProviderKind::Claude,
                    rig.channel,
                    watch.clone(),
                )
            },
            |sample| sample.0.reason == "superseded",
        )
        .await;
        let socket = match &stamp.namespace.as_ref().unwrap().inventory {
            Inventory::Empty(EmptyReason::MissingSocket(path)) => path.clone(),
            other => panic!("fresh private namespace expected: {other:?}"),
        };
        assert!(socket.starts_with(rig.root.path()), "{socket:?}");
        let dir = socket.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            socket,
            _namespace: namespace,
        }
    }
    fn tmux(&self, args: &[&str]) -> String {
        let output = crate::services::platform::binary_resolver::runtime_command("tmux")
            .unwrap()
            .arg("-S")
            .arg(&self.socket)
            .args(["-u", "-f", "/dev/null"])
            .args(args)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    fn start(&self, name: &str) -> String {
        self.tmux(&[
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{session_id}",
            "-s",
            name,
            "sleep 600",
        ])
    }
}
impl Drop for HostSessions {
    fn drop(&mut self) {
        let _ = crate::services::platform::binary_resolver::runtime_command("tmux")
            .unwrap()
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
    }
}

/// A finished fresh routine run that recorded `name` and ran its turn in `channel`.
async fn routine_ran(rig: &Rig, name: &str, channel: u64) {
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let key = adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        name,
    );
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('brief', 'b.js', 'brief')")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, status, turn_id, result_json,
                                   owned_tmux_session, finished_at)
         VALUES ('run', 'brief', 'succeeded', 'turn', $1, $2, NOW())",
    )
    .bind(serde_json::json!({"channel_id": channel.to_string()}))
    .bind(key)
    .execute(pool)
    .await
    .unwrap();
}

async fn unbound(rig: &Rig) -> (Observed, Stamp, Arc<Mutex<Watch>>) {
    assert!(
        rig.shared
            .tmux_watchers
            .channel_binding(&rig.channel)
            .is_none()
    );
    let watch = Arc::new(Mutex::new(Watch::default()));
    let (answer, stamp) = settled_owner_observation(
        "A2_STABLE_OBSERVATION superseded_retries",
        || {
            read(
                &rig.shared,
                &ProviderKind::Claude,
                rig.channel,
                watch.clone(),
            )
        },
        |sample| sample.0.reason == "superseded",
    )
    .await;
    let live = match &stamp.namespace.as_ref().unwrap().inventory {
        Inventory::Sessions(names) => names.clone(),
        other => panic!("live host inventory expected: {other:?}"),
    };
    assert!(live.iter().any(|name| name == MANUAL), "{live:?}");
    (answer, stamp, watch)
}

/// A manual session and a routine session that ran elsewhere leave the channel idle; an unowned
/// AgentDesk session, a failed routine read or a routine moved here keeps it unknown.
#[tokio::test(flavor = "current_thread")]
async fn unrelated_host_sessions_leave_a_session_less_channel_idle_pg() {
    let rig = Rig::new_on(make, 69_183_101, false, false).await;
    let host = HostSessions::new(&rig).await;
    host.start(MANUAL);
    host.start(ROUTINE);
    let unknown = observed(Activity::Unknown, "session_identity_unresolved");
    assert_eq!(unbound(&rig).await.0, unknown, "routine without evidence");
    routine_ran(&rig, ROUTINE, THREAD).await;
    let (answer, stamp, watch) = unbound(&rig).await;
    assert_eq!(answer, observed(Activity::Idle, "no_session"));
    assert!(stamp.publish(&watch, || ()).await.is_some());

    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let moved = format!(r#"{{"channel_id": "{}"}}"#, rig.channel);
    let moved_here = sqlx::query("UPDATE routine_runs SET result_json = $1::jsonb").bind(&moved);
    moved_here.execute(pool).await.unwrap();
    assert!(
        stamp.publish(&watch, || ()).await.is_none(),
        "an ownership change after the read published the old absence"
    );
    assert_eq!(
        unbound(&rig).await.0,
        observed(Activity::Unknown, "watcher_unbound")
    );

    let back = format!(r#"{{"channel_id": "{THREAD}"}}"#);
    let back = sqlx::query("UPDATE routine_runs SET result_json = $1::jsonb").bind(&back);
    back.execute(pool).await.unwrap();
    let hidden = "ALTER TABLE routine_runs RENAME TO routine_runs_hidden";
    sqlx::query(hidden).execute(pool).await.unwrap();
    assert_eq!(unbound(&rig).await.0, unknown, "a failed routine read");
    let shown = "ALTER TABLE routine_runs_hidden RENAME TO routine_runs";
    sqlx::query(shown).execute(pool).await.unwrap();

    host.start(STRAY);
    assert_eq!(
        unbound(&rig).await.0,
        unknown,
        "an unowned AgentDesk session"
    );
}

fn queued(id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(200),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: text.into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

/// Input queued while the channel read unknown stays queued, then drains in order, once each, by
/// the automatic dequeue once only unrelated host sessions remain.
#[tokio::test(flavor = "current_thread")]
async fn queued_input_drains_in_order_once_unrelated_sessions_remain_pg() {
    let rig = Rig::new_on(make, 69_183_102, false, false).await;
    let _turn_mode = TestConfirmation::new(rig.channel.get());
    let host = HostSessions::new(&rig).await;
    host.start(MANUAL);
    host.start(ROUTINE);
    let unknown = observed(Activity::Unknown, "session_identity_unresolved");
    assert_eq!(unbound(&rig).await.0, unknown);
    let mailbox = rig.shared.mailbox(rig.channel);
    for (id, text) in [(701, "A"), (702, "B")] {
        let token = &rig.shared.token_hash;
        let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, token, None);
        let enqueued = mailbox.enqueue(queued(id, text), persistence).await;
        assert!(enqueued.enqueued);
    }
    let take = crate::services::discord::mailbox_take_next_automatic_intervention;
    let held = take(&rig.shared, &ProviderKind::Claude, rig.channel).await;
    assert!(held.intervention.is_none(), "an unknown channel dequeued");
    let queue = mailbox.snapshot().await.intervention_queue;
    let texts: Vec<_> = queue.iter().map(|item| item.text.as_str()).collect();
    assert_eq!(texts, ["A", "B"]);

    routine_ran(&rig, ROUTINE, THREAD).await;
    assert_eq!(
        unbound(&rig).await.0,
        observed(Activity::Idle, "no_session")
    );
    let mut taken = Vec::new();
    for _ in 0..3 {
        let outcome = take(&rig.shared, &ProviderKind::Claude, rig.channel).await;
        let Some(intervention) = outcome.intervention else {
            break;
        };
        taken.push(intervention.text.clone());
        crate::services::discord::mailbox_abandon_unclaimed_dispatch_after_success(
            &rig.shared,
            &ProviderKind::Claude,
            rig.channel,
            intervention.message_id,
            outcome.dispatch_lease.expect("automatic dequeue lease"),
        )
        .await;
    }
    assert_eq!(taken, ["A", "B"]);
    assert!(mailbox.snapshot().await.intervention_queue.is_empty());
}

/// The start gate and the human-input deliver both pass such a channel, and the deliver starts
/// exactly one turn.
#[tokio::test(flavor = "current_thread")]
async fn start_gate_and_deliver_start_once_beside_unrelated_sessions_pg() {
    let rig = Rig::new_on(make, 69_183_103, false, false).await;
    let _turn_mode = TestConfirmation::new(rig.channel.get());
    let host = HostSessions::new(&rig).await;
    host.start(MANUAL);
    host.start(ROUTINE);
    routine_ran(&rig, ROUTINE, THREAD).await;
    let channel = rig.channel.get();
    {
        let mut settings = rig.shared.settings.write().await;
        settings.owner_user_id = Some(100);
        settings.allowed_user_ids = vec![200];
        settings.allowed_channel_ids = vec![channel];
    }
    let registry = HealthRegistry::new();
    registry.register("claude".into(), rig.shared.clone()).await;
    let begun = start_without_gateway(channel);
    let provider = ProviderKind::Claude;
    let hold = external_turn_hold_for_start(Some(&registry), &provider, channel).await;
    assert_eq!(hold, None);
    let request = || HumanInputRequest {
        channel_id: rig.channel,
        provider: ProviderKind::Claude,
        text: "status?".into(),
        author_id: 200,
        source: "imessage".into(),
        metadata: None,
        channel_name_hint: None,
    };
    let first = deliver_human_input(&registry, request()).await.unwrap();
    let HumanInputDelivery::Started { turn_id } = &first else {
        panic!("{first:?}");
    };
    assert!(
        turn_id.starts_with(&format!("discord:{channel}:")),
        "{turn_id}"
    );
    let started = tokio::time::timeout(std::time::Duration::from_secs(1), begun.notified());
    assert!(started.await.is_ok(), "the deliver never began its start");
    let second = deliver_human_input(&registry, request()).await.unwrap();
    assert!(
        matches!(&second, HumanInputDelivery::Queued { reason, .. } if reason == "turn_active"),
        "a second start ran beside the first: {second:?}"
    );
}

async fn post_start(
    app: &axum::Router,
    agent: &str,
) -> (axum::http::StatusCode, serde_json::Value) {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method(axum::http::Method::POST)
        .uri(format!("/agents/{agent}/turn/start"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(r#"{"prompt": "status?"}"#))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// The turn-start route answers such a channel with a started turn whose provider runs once.
#[tokio::test(flavor = "current_thread")]
async fn turn_start_route_runs_one_provider_turn_beside_unrelated_sessions_pg() {
    let rig = Rig::new_on(make, 69_183_104, false, false).await;
    let _turn_mode = TestConfirmation::new(rig.channel.get());
    let host = HostSessions::new(&rig).await;
    host.start(MANUAL);
    host.start(ROUTINE);
    routine_ran(&rig, ROUTINE, THREAD).await;
    let channel = rig.channel.get();
    let pool = rig.shared.pg_pool.clone().unwrap();
    let seed = crate::db::agents::insert_agent_channels_for_tests;
    seed(&pool, "e1-route", Some(&channel.to_string()), None).await;
    let (app, server) = route_app(&rig).await;
    assert_starts_once(&rig, &app).await;
    server.abort();
}

async fn completed_snapshot_on_disconnected_channel(rig: &Rig, host: &HostSessions) -> String {
    use crate::services::discord::session_idle_cleanup::mark_session_disconnected_for_idle_cleanup;
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let channel = rig.channel.to_string();
    crate::db::agents::insert_agent_channels_for_tests(pool, "e1-route", Some(&channel), None)
        .await;
    let provider = ProviderKind::Claude;
    let token = &rig.shared.token_hash;
    let primary = rig.name();
    let primary_id = host.start(&primary);
    let key = adk_session::build_namespaced_session_key(token, &provider, &primary);
    inflight::seed_session_row_hashed(pool, &key, rig.channel.get(), token, None).await;
    assert!(mark_session_disconnected_for_idle_cleanup(Some(pool), &key).await);
    host.tmux(&["kill-session", "-t", &primary_id]);

    let id = "smsg_7513-disconnected";
    let name = provider.build_tmux_session_name(&format!("scheduled:{id}"));
    let launched = chrono::Utc::now();
    let session = host.start(&name);
    let marker = marker_path(&name, "spawn_nonce");
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, "old").unwrap();
    rig.history(&name);
    let finished = chrono::Utc::now();
    let key = adk_session::build_namespaced_session_key(token, &provider, &name);
    sqlx::query("INSERT INTO scheduled_message_context_snapshots (id, source_channel_id, transcript_frontier, rendered_context, pair_count, content_digest) VALUES ('snapshot', $1, 0, 'frozen', 0, repeat('0', 64))")
        .bind(&channel).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO scheduled_messages (id, content, target_channel_id, delivery_kind, agent_id, scheduled_at, context_strategy, context_snapshot_id, status) VALUES ($1, 'body', $2, 'agent', 'e1-route', $3, 'snapshot', 'snapshot', 'sent')")
        .bind(id).bind(&channel).bind(launched).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO turns (turn_id, session_key, channel_id, provider, session_id, started_at, finished_at) VALUES ('scheduled-turn', $1, $2, 'claude', 'parent', $3, $4)")
        .bind(&key).bind(&channel).bind(launched).bind(finished).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO scheduled_message_deliveries (id, scheduled_message_id, fire_scheduled_at, resume_scheduled_at, delivery_kind, status, claim_token, turn_id, launch_committed_at, turn_outcome, turn_outcome_at) VALUES ('delivery', $1, $2, $2, 'agent', 'sent', 'claim', 'scheduled-turn', $2, 'delivered', $3)")
        .bind(id).bind(launched).bind(finished).execute(pool).await.unwrap();
    session
}

#[tokio::test(flavor = "current_thread")]
async fn snapshot_cutover_before_0230_unblocks_turn_start_pg() {
    use crate::services::tui_prompt_dedupe::binding_events::{BindingTarget, binding_events_since};
    for (channel, retire) in [(69_183_109, false), (69_183_113, true)] {
        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let rig = Rig::with_schema_on(make, channel, false, false, live, Some(229)).await;
        let _turn_mode = TestConfirmation::new(channel);
        let host = HostSessions::new(&rig).await;
        host.start(MANUAL);
        host.start(ROUTINE);
        routine_ran(&rig, ROUTINE, THREAD).await;
        let session = completed_snapshot_on_disconnected_channel(&rig, &host).await;
        let pool = rig.shared.pg_pool.as_ref().unwrap();
        let binding = binding_events_since(channel, 0).unwrap().pop().unwrap();
        let BindingTarget::Source(source) = &binding.new else {
            panic!("expected a verified snapshot binding");
        };
        let nonce =
            std::fs::read_to_string(marker_path(&binding.tmux_session, "spawn_nonce")).unwrap();
        assert_eq!(binding.execution_nonce.as_deref(), Some(nonce.as_str()));
        let key = adk_session::build_namespaced_session_key(
            &rig.shared.token_hash,
            &ProviderKind::Claude,
            &binding.tmux_session,
        );
        let completed: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM scheduled_messages m
                JOIN scheduled_message_deliveries d ON d.scheduled_message_id = m.id
                JOIN turns t ON t.turn_id = d.turn_id
                WHERE m.context_strategy = 'snapshot' AND d.turn_outcome = 'delivered'
                  AND t.session_key = $1 AND t.session_id = $2 AND t.channel_id = $3
                  AND $4 BETWEEN d.launch_committed_at AND d.turn_outcome_at
            )",
        )
        .bind(key)
        .bind(&source.session_id)
        .bind(channel.to_string())
        .bind(binding.committed_at)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(completed);
        let target = format!("{session} {}", binding.tmux_session);
        assert!(
            host.tmux(&["list-sessions", "-F", "#{session_id} #{session_name}"])
                .lines()
                .any(|row| row == target)
        );
        assert!(
            inflight::load_inflight_state_read_only_result(&ProviderKind::Claude, channel)
                .unwrap()
                .is_none()
        );
        if retire {
            host.tmux(&["kill-session", "-t", &session]);
            let names = host.tmux(&["list-sessions", "-F", "#{session_name}"]);
            assert_eq!(
                names.lines().collect::<std::collections::BTreeSet<_>>(),
                [MANUAL, ROUTINE].into()
            );
        }
        crate::db::postgres::migrate(pool).await.unwrap();
        let dropped: bool =
            sqlx::query_scalar("SELECT to_regclass('scheduled_message_deliveries') IS NULL")
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(dropped);
        let (app, server) = route_app(&rig).await;
        if retire {
            assert_eq!(
                unbound(&rig).await.0,
                observed(Activity::Idle, "no_session")
            );
            assert_starts_once(&rig, &app).await;
        } else {
            let (status, body) = post_start(&app, "e1-route").await;
            assert_eq!(status, axum::http::StatusCode::CONFLICT, "{body}");
            assert_eq!(body["reason"], "turn_activity_unknown");
        }
        server.abort();
    }
}

async fn route_app(rig: &Rig) -> (axum::Router, tokio::task::JoinHandle<()>) {
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    let channel = rig.channel.get();
    let pool = rig.shared.pg_pool.clone().unwrap();
    let workspace = rig.root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut core = rig.shared.core.lock().await;
    core.sessions.get_mut(&rig.channel).unwrap().current_path =
        Some(workspace.display().to_string());
    drop(core);
    let mock = discord_mock::DiscordMockState::new();
    mock.allow_channel(channel);
    let (proxy, gateway, server) = discord_mock::start(mock).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    assert!(rig.shared.http.cached_serenity_ctx.set(ctx).is_ok());
    assert!(
        rig.shared
            .http
            .cached_bot_token
            .set("test-token".into())
            .is_ok()
    );
    let registry = Arc::new(HealthRegistry::new());
    registry.register("claude".into(), rig.shared.clone()).await;
    let config = crate::config::Config::default();
    let engine = crate::ke_engine_test_host::policy_engine(&config).unwrap();
    let broadcast = crate::eventbus::new_broadcast();
    let buffer = crate::eventbus::spawn_batch_flusher(broadcast.clone());
    let app = crate::server::routes::api_router_with_pg(
        engine,
        config,
        broadcast,
        buffer,
        Some(registry),
        Some(pool),
    );

    (app, server)
}

async fn assert_starts_once(rig: &Rig, app: &axum::Router) {
    use crate::services::discord::router::message_handler::{
        CLAUDE_LEGACY_PROBE, INPUT_EFFECT_PROBE, InputEffectProbe,
    };
    use crate::services::discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let channel = rig.channel.get();
    let (entered, ran) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let probe = InputEffectProbe {
        channel,
        entered,
        release: wait,
        terminal_before_release: false,
    };
    assert!(INPUT_EFFECT_PROBE.lock().unwrap().replace(probe).is_none());
    let extra_starts = Arc::new(AtomicUsize::new(0));
    let extra = extra_starts.clone();
    assert!(
        CLAUDE_LEGACY_PROBE
            .lock()
            .unwrap()
            .replace((
                channel,
                Box::new(move || {
                    extra.fetch_add(1, Ordering::SeqCst);
                    Err("duplicate provider start".into())
                })
            ))
            .is_none()
    );
    let (completed, completion) = tokio::sync::oneshot::channel();
    assert!(
        BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap()
            .replace((rig.channel, completed))
            .is_none()
    );
    let (status, body) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        post_start(app, "e1-route"),
    )
    .await
    .expect("turn/start admission exceeded its bound");
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(
        (&body["ok"], &body["status"]),
        (&serde_json::json!(true), &serde_json::json!("started"))
    );
    let turn_id = body["turn_id"].as_str().unwrap_or_default();
    assert!(
        turn_id
            .strip_prefix(&format!("discord:{channel}:"))
            .and_then(|id| id.parse::<u64>().ok())
            .is_some_and(|id| id != 0),
        "{body}"
    );
    let ran = tokio::time::timeout(std::time::Duration::from_secs(10), ran).await;
    assert!(
        matches!(ran, Ok(Ok(_))),
        "the started turn never reached its provider"
    );
    assert_ne!(ran.unwrap().unwrap(), std::thread::current().id());
    let inflight = inflight::load_inflight_state(&ProviderKind::Claude, channel).unwrap();
    assert_eq!(
        turn_id,
        format!("discord:{channel}:{}", inflight.user_msg_id)
    );
    let (again, refused) = post_start(app, "e1-route").await;
    assert_eq!(again, axum::http::StatusCode::CONFLICT, "{refused}");
    assert!(INPUT_EFFECT_PROBE.lock().unwrap().is_none());
    release.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), completion)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(extra_starts.load(Ordering::SeqCst), 0, "duplicate starter");
    CLAUDE_LEGACY_PROBE.lock().unwrap().take();
    eprintln!("E1_ROUTE_START channel={channel} starter=1 extra=0 skip=0");
}

#[tokio::test(flavor = "current_thread")]
async fn live_primary_without_watcher_stays_unknown_pg() {
    let rig = Rig::new_on(make, 69_183_108, false, false).await;
    let _turn_mode = TestConfirmation::new(rig.channel.get());
    let host = HostSessions::new(&rig).await;
    host.start(MANUAL);
    host.start(&ProviderKind::Claude.build_tmux_session_name(&format!("s1e-{}", rig.channel)));
    assert_eq!(
        unbound(&rig).await.0,
        observed(Activity::Unknown, "watcher_unbound")
    );
    let registry = HealthRegistry::new();
    registry.register("claude".into(), rig.shared.clone()).await;
    assert_eq!(
        external_turn_hold_for_start(Some(&registry), &ProviderKind::Claude, rig.channel.get())
            .await,
        Some(crate::domain::human_input::ExternalHold::Unknown)
    );
}

#[derive(Clone, Default)]
struct LogSink(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl LogSink {
    fn leaf_lines(&self) -> Vec<String> {
        let logs = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        let lines = logs.lines().filter(|l| l.contains("unbound hold leaf"));
        lines.map(str::to_owned).collect()
    }
}

/// The Hold leaf behind an unresolved answer is logged once while it repeats, again after the
/// channel settles Idle or reads Bound, and under its own label when the leaf changes.
#[tokio::test(flavor = "current_thread")]
async fn unresolved_hold_leaf_is_logged_once_per_transition_pg() {
    use crate::services::discord::TmuxWatcherHandle;
    let rig = Rig::new_on(make, 69_183_105, false, false).await;
    let host = HostSessions::new(&rig).await;
    host.start(MANUAL);
    host.start(STRAY);
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _guard = tracing::subscriber::set_default(subscriber);
    let unknown = observed(Activity::Unknown, "session_identity_unresolved");
    assert_eq!(unbound(&rig).await.0, unknown);
    assert_eq!(unbound(&rig).await.0, unknown);
    let lines = sink.leaf_lines();
    assert_eq!(lines.len(), 1, "a repeated leaf logged again: {lines:?}");
    let line = &lines[0];
    for field in [
        format!("channel_id={}", rig.channel),
        r#"leaf="owner_unresolved""#.into(),
        r#"unresolved_owners=["AgentDesk-claude-stray"]"#.into(),
        "unresolved_owner_count=1".into(),
        "exact_matches_canonical=true".into(),
        "inflight=false".into(),
    ] {
        assert!(line.contains(&field), "{field} missing: {line}");
    }
    assert!(!line.contains(&rig.shared.token_hash), "{line}");

    host.tmux(&["kill-session", "-t", STRAY]);
    assert_eq!(
        unbound(&rig).await.0,
        observed(Activity::Idle, "no_session")
    );
    host.start(STRAY);
    assert_eq!(unbound(&rig).await.0, unknown);
    assert_eq!(sink.leaf_lines().len(), 2, "settling Idle did not re-arm");

    rig.shared.tmux_watchers.insert(
        rig.channel,
        TmuxWatcherHandle {
            tmux_session_name: MANUAL.into(),
            output_path: rig.root.path().join("bound.jsonl").display().to_string(),
            paused: Arc::new(false.into()),
            resume_offset: Arc::new(Mutex::new(None)),
            cancel: Arc::new(false.into()),
            pause_epoch: Arc::new(0.into()),
            turn_delivered: Arc::new(false.into()),
            last_heartbeat_ts_ms: Arc::new(chrono::Utc::now().timestamp_millis().into()),
        },
    );
    let reading_now = crate::services::discord::turn_presence::activity::reading_now;
    reading_now(&rig.shared, &ProviderKind::Claude, rig.channel).await;
    assert!(rig.shared.tmux_watchers.remove(&rig.channel).is_some());
    assert_eq!(unbound(&rig).await.0, unknown);
    assert_eq!(sink.leaf_lines().len(), 3, "a Bound read did not re-arm");

    let other = ProviderKind::Claude.build_tmux_session_name("other");
    let token = &rig.shared.token_hash;
    let key = adk_session::build_namespaced_session_key(token, &ProviderKind::Claude, &other);
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    inflight::seed_session_row_hashed(pool, &key, rig.channel.get(), token, None).await;
    assert_eq!(unbound(&rig).await.0, unknown);
    let lines = sink.leaf_lines();
    assert_eq!(lines.len(), 4, "{lines:?}");
    for field in [
        r#"leaf="exact_canonical_mismatch""#,
        r#"exact="missing""#,
        r#"canonical="found""#,
        "exact_matches_canonical=false",
    ] {
        assert!(lines[3].contains(field), "{field} missing: {}", lines[3]);
    }
    assert!(!lines[3].contains(token.as_str()), "{}", lines[3]);
}

#[path = "receipt_tests.rs"]
mod receipt_tests;

#[path = "cross_runtime_owner_e2e_tests.rs"]
mod cross_runtime_owner_e2e_tests;
