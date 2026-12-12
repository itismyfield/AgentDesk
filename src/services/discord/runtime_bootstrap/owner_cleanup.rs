//! Local control work is independent of provider execution and the gateway role.
use super::*;
use crate::logging::pg_census;
use crate::services::claude_tui::hook_relay::failure_sweep;
use crate::services::cluster::intake_router_hook::owner_record::cleanup;
use std::collections::HashSet;
use std::sync::Mutex;
use tracing::Instrument as _;

pub(super) fn spawn(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let mut deliveries = start_recorded(shared, provider);
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    let shared = shared.clone();
    let provider = provider.clone();
    let running = Arc::new(Mutex::new(HashSet::new()));
    crate::services::resident_loops::spawn_resident(
        format!("{}:owner_cleanup", provider.as_str()),
        async move {
            let mut cadence = ControlCadence::default();
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                // Claude and Codex TUI relays each sweep their own marker directory.
                let marker_provider = match &provider {
                    ProviderKind::Claude => Some("claude"),
                    ProviderKind::Codex => Some("codex"),
                    _ => None,
                };
                if let Some(marker_provider) = marker_provider
                    && let Some(root) = crate::config::runtime_root()
                {
                    drop(failure_sweep::sweep_due(
                        root,
                        marker_provider,
                        chrono::Utc::now(),
                    ));
                }
                publish_routing_owner(&shared, &provider).await;
                let busy = !running.lock().unwrap_or_else(|p| p.into_inner()).is_empty();
                let control = cadence
                    .advance_control(&pool, provider.as_str(), busy, || {
                        crate::db::postgres::pressure_snapshot(&pool).should_yield()
                    })
                    .await;
                let config = crate::config_live_reload::current();
                let tui_o = config
                    .as_ref()
                    .map(|config| crate::services::tui_o::channel_policy::tui_o_of(config));
                if provider == ProviderKind::Antigravity
                    && !inflight::removal::recorded_journals().is_empty()
                {
                    if deliveries
                        .as_ref()
                        .is_none_or(tokio::task::JoinHandle::is_finished)
                    {
                        deliveries = start_recorded(&shared, &provider);
                    }
                } else {
                    refresh_writers(&shared, &provider, tui_o).await;
                }
                let configured = crate::services::tui_o::cutover::boot_snapshot()
                    .and_then(|s| s.configured_id().map(str::to_owned));
                let Some(keep_active) = control else {
                    continue;
                };
                let Ok(local) =
                    super::o_writer_host::local_id(configured.as_deref(), Duration::from_secs(10))
                        .await
                else {
                    continue;
                };
                let rows = match tokio::time::timeout(
                    Duration::from_secs(3),
                    cleanup::due(&pool, provider.as_str(), &local)
                        .instrument(pg_census::path("owner_cleanup.due")),
                )
                .await
                {
                    Ok(Ok(rows)) => rows,
                    error => {
                        tracing::warn!(?error, "owner cleanup read deferred");
                        continue;
                    }
                };
                cadence.finish_control(keep_active || !rows.is_empty());
                for row in rows {
                    if !running
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(row.id)
                    {
                        continue;
                    }
                    let pool = pool.clone();
                    let shared = shared.clone();
                    let running = running.clone();
                    tokio::spawn(async move {
                        struct Running(Arc<Mutex<HashSet<i64>>>, i64);
                        impl Drop for Running {
                            fn drop(&mut self) {
                                self.0
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&self.1);
                            }
                        }
                        let _running = Running(running, row.id);
                        let result = reconcile_one(&pool, &shared, &row).await;
                        if let Err(error) = result {
                            tracing::warn!(%error,operation=%row.routing_cleanup.operation,"owner cleanup retry retained");
                        }
                    });
                }
            }
        },
    );
}

const IDLE_PASSES: u32 = 3;
const MAX_PRESSURE_SKIPS: u32 = 3;

#[derive(Default)]
struct ControlCadence {
    idle: u32,
    pressure_skips: u32,
}

impl ControlCadence {
    fn control_due(&mut self, busy: bool, pressured: impl FnOnce() -> bool) -> bool {
        if busy {
            self.idle = 0;
            self.pressure_skips = 0;
            return true;
        }
        // Count pressure on every tick so idle backoff cannot delay the forced pass.
        if pressured() {
            if self.pressure_skips < MAX_PRESSURE_SKIPS {
                self.pressure_skips = self.pressure_skips.saturating_add(1);
                return false;
            }
            self.pressure_skips = 0;
            return true;
        }
        self.pressure_skips = 0;
        if self.idle >= IDLE_PASSES && self.idle < IDLE_PASSES + 2 {
            self.idle = self.idle.saturating_add(1);
            return false;
        }
        true
    }

    /// A completed pass with held or due work restores the normal cadence.
    fn finish_control(&mut self, keep_active: bool) {
        self.idle = if keep_active {
            0
        } else {
            self.idle.saturating_add(1).min(IDLE_PASSES)
        };
    }

    /// Returns whether the pass should stay active, or skips the control reads for this tick.
    async fn advance_control(
        &mut self,
        pool: &sqlx::PgPool,
        provider: &str,
        busy: bool,
        pressured: impl FnOnce() -> bool,
    ) -> Option<bool> {
        if !self.control_due(busy, pressured) {
            return None;
        }
        let result = async {
            // Remember held work before advancement can remove it from the queue.
            let held: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE provider=$1 AND routing_state='held')",
            )
            .bind(provider)
            .fetch_one(pool)
            .await?;
            if held {
                cleanup::advance_pending(pool, provider).await?;
            }
            Ok::<_, sqlx::Error>(held)
        }
        .instrument(pg_census::path("owner_cleanup.advance_pending"))
        .await;
        let held = match result {
            Ok(held) => held,
            Err(error) => {
                tracing::warn!(%error, "stored owner transition remains pending");
                true
            }
        };
        if held {
            self.idle = 0;
        }
        Some(busy || held)
    }
}

fn start_recorded(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) -> Option<tokio::task::JoinHandle<()>> {
    if *provider != ProviderKind::Antigravity || inflight::removal::recorded_journals().is_empty() {
        return None;
    }
    let shared = shared.clone();
    Some(tokio::spawn(async move {
        refresh_writers(&shared, &ProviderKind::Antigravity, None).await;
    }))
}

pub(super) async fn refresh_writers(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&crate::services::tui_o::shadow::tap::TuiOConfig>,
) {
    super::owner_execution::refresh(provider, shared.pg_pool.as_ref())
        .instrument(pg_census::path("owner_cleanup.execution_refresh"))
        .await;
    if *provider == ProviderKind::Antigravity {
        super::o_writer_host::recorded_recovery::refresh(shared).await;
        return;
    }
    super::o_writer_host::resume_gateway(shared, provider, config).await;
    if config.is_some() {
        super::o_writer_host::spawn_execution(shared, provider, config);
    }
}

/// This runtime vouches only for itself: control is this loop, REST is its own prepared client.
pub(super) async fn publish_routing_owner(shared: &SharedData, provider: &ProviderKind) {
    let rest = super::o_writer_host::prepare_owner_rest(shared).await;
    crate::services::cluster::intake_worker_capabilities::publish_routing_owner(
        provider.as_str(),
        rest,
    );
}

async fn reconcile_one(
    pool: &sqlx::PgPool,
    shared: &Arc<SharedData>,
    row: &cleanup::Record,
) -> Result<(), sqlx::Error> {
    cleanup::advance(pool, row.id).await?;
    let Some(claimed) = cleanup::claim(pool, row).await? else {
        return Ok(());
    };
    let response = super::super::commands::control::execution_cleanup::run(shared, &claimed).await;
    cleanup::respond(pool, &claimed, response).await?;
    cleanup::advance(pool, claimed.id).await?;
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::services::cluster::intake_router_hook::owner_record::cleanup::tests::Fixture;
    use crate::services::discord::{
        make_shared_data_for_tests, outbound::o_writer_io::GatewayPort, rest_for_test,
    };
    use crate::services::tui_o::shadow::tap::TuiOConfig;
    use crate::services::tui_o::writer::agy_delivery::{
        DONE_FOOTER, replay_test_support::Scenario,
    };
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    use serde_json::{Value, json};
    use std::sync::atomic::Ordering;

    /// idle control reads (`advance_pending` + `due`) drop to every third tick; due work
    /// or an in-flight cleanup restores the 2 s cadence, and pool pressure yields the tick.
    #[test]
    fn i8468_idle_owner_control_reads_back_off_and_resume_on_work() {
        let mut cadence = ControlCadence::default();
        let mut empty_tick = || {
            let run = cadence.control_due(false, || false);
            if run {
                cadence.finish_control(false);
            }
            run
        };
        let ran: Vec<bool> = (0..12).map(|_| empty_tick()).collect();
        assert_eq!(ran.iter().filter(|run| **run).count(), 6, "{ran:?}");
        assert!(
            cadence.control_due(true, || false),
            "in-flight cleanup polls at once"
        );
        assert_eq!(cadence.idle, 0);
        assert!(
            !cadence.control_due(false, || true),
            "pool pressure yields the tick"
        );
    }
    #[tokio::test]
    async fn owner_cleanup_pool_pressure_regression_pg() {
        let fixture = Fixture::with_native(73369322, None).await;
        let claimed = cleanup::claim(&fixture.pool, &fixture.row().await)
            .await
            .unwrap()
            .unwrap();
        assert!(
            cleanup::respond(&fixture.pool, &claimed, cleanup::Response::Ended)
                .await
                .unwrap()
        );
        let delivery = claimed.routing_cleanup.pending;
        let routing_state = || {
            sqlx::query_scalar::<_, String>("SELECT routing_state FROM intake_outbox WHERE id=$1")
                .bind(delivery)
                .fetch_one(&fixture.pool)
        };
        assert_eq!(routing_state().await.unwrap(), "held");

        let mut cadence = ControlCadence {
            idle: 3,
            ..Default::default()
        };
        for _ in 0..MAX_PRESSURE_SKIPS {
            assert_eq!(
                cadence
                    .advance_control(&fixture.pool, "claude", false, || true)
                    .await,
                None,
                "pool pressure reserves foreground headroom on the first three ticks"
            );
        }
        assert_eq!(
            cadence
                .advance_control(&fixture.pool, "claude", false, || true)
                .await,
            Some(true),
            "persistent pressure must allow a control pass within four ticks"
        );
        assert_eq!(routing_state().await.unwrap(), "admitted");
        assert_eq!(
            cadence.idle, 0,
            "processing held work restores the active cadence"
        );
        assert!(
            cadence.control_due(true, || true),
            "an in-flight cleanup must be able to poll under pressure"
        );
    }

    #[tokio::test]
    async fn owner_cleanup_actual_periodic_pass_waits_busy_and_resumes_without_input_pg() {
        if !cutover::test_override::isolated_binding_case(concat!(
            module_path!(),
            "::owner_cleanup_actual_periodic_pass_waits_busy_and_resumes_without_input_pg"
        )) {
            return;
        }
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 73369320;
        let binding =
            super::super::super::commands::control::execution_cleanup::tests::native(channel);
        let fake = crate::services::provider_teardown::test_support::FakeTmux::install(
            binding["owner"].as_str().unwrap(),
        );
        fake.fail_kills();
        let fx = Fixture::with_native(channel, Some(binding)).await;
        let config:crate::config::Config=serde_json::from_value(serde_json::json!({"server":{},"cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-b"},"agents":[{"id":"custody-agent","name":"owner","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],"tui_o":{"writer":{"channels":[channel]}}})).unwrap();
        let _selection =
            cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
            fx.pool.clone(),
        ));
        let pin = shared
            .session_transition_locks
            .lock(ChannelId::new(channel))
            .lock_owned()
            .await;
        spawn(&shared, &ProviderKind::Claude);
        tokio::time::sleep(Duration::from_secs(15)).await;
        let busy = fx.row().await;
        assert!(matches!(
            busy.routing_cleanup_state.as_str(),
            "busy" | "running"
        ));
        assert!(busy.routing_cleanup_seen.is_some());
        let active:String=sqlx::query_scalar("SELECT owner_instance_id FROM intake_session_owners WHERE provider='claude' AND raw_channel_id=$1 AND status='active'").bind(channel.to_string()).fetch_one(&fx.pool).await.unwrap();
        assert_eq!(
            active, "mac-a",
            "a responsive Busy operation must outlive the control deadline"
        );
        drop(pin);
        let failed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let row = fx.row().await;
                if row.routing_cleanup_attempts > 0
                    && matches!(row.routing_cleanup_state.as_str(), "retry" | "deferred")
                {
                    break row;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the first physical normal end must fail without claiming success");
        assert_ne!(failed.routing_cleanup_state, "ended");
        let owner = failed.routing_cleanup.native.as_ref().unwrap()["owner"]
            .as_str()
            .unwrap();
        let recovered = crate::services::provider_teardown::test_support::FakeTmux::install(owner);
        recovered.become_missing_after_kill();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if fx.row().await.routing_cleanup_state == "ended" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the resident loop must retry the failed original operation without new input");
        let ended = fx.row().await;
        assert_eq!(
            ended.routing_cleanup.operation,
            failed.routing_cleanup.operation
        );
        assert!(ended.routing_cleanup_attempts > failed.routing_cleanup_attempts);
        assert!(
            recovered
                .take_calls()
                .iter()
                .any(|call| call.starts_with("kill-session"))
        );
        tokio::time::timeout(Duration::from_secs(10),async{
            loop{
                let target:Option<String>=sqlx::query_scalar("SELECT target_instance_id FROM intake_outbox WHERE channel_id=$1 AND routing_state='admitted' AND status='pending'").bind(channel.to_string()).fetch_optional(&fx.pool).await.unwrap();
                if target.as_deref()==Some("mac-b"){break}
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }).await.expect("periodic pass must release the durable input without a callback or fresh message");
        assert_eq!(
            fx.row().await.routing_cleanup_state,
            "ended",
            "only the confirmed normal end may report success"
        );
        let row = crate::db::intake_outbox::claim_pending_for_target_except(
            &fx.pool,
            "mac-b",
            "claude",
            "periodic-fixture",
            &[],
        )
        .await
        .unwrap()
        .unwrap();
        crate::db::intake_outbox::mark_accepted(&fx.pool, row.id, "periodic-fixture")
            .await
            .unwrap();
        crate::db::intake_outbox::mark_spawned(&fx.pool, row.id, "periodic-fixture")
            .await
            .unwrap();
        let binding = serde_json::json!({"native":"fresh-on-peer"});
        let permit=crate::services::cluster::intake_router_hook::owner_record::input_start::prepare(&fx.pool,crate::services::cluster::intake_router_hook::owner_record::input_start::StartRequest{delivery_id:row.id,executor:"mac-b",claim_owner:"periodic-fixture",incarnation:"periodic-runtime",frame:"new source",native_binding:&binding}).await.unwrap();
        let count = std::sync::atomic::AtomicUsize::new(0);
        permit
            .submit("new source", &binding, |_| async {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
            .await
            .unwrap();
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn owner_cleanup_healthy_peer_advances_without_old_end_ack_pg() {
        if !cutover::test_override::isolated_binding_case(concat!(
            module_path!(),
            "::owner_cleanup_healthy_peer_advances_without_old_end_ack_pg"
        )) {
            return;
        }
        let _root = crate::config::TestRuntimeRootGuard::new();
        let channel = 73369321;
        let fx = Fixture::with_native(channel, None).await;
        let config:crate::config::Config=serde_json::from_value(serde_json::json!({"server":{},"cluster":{"enabled":true,"instance_id":"mac-b","gateway_preferred_instance_id":"mac-a"},"agents":[{"id":"custody-agent","name":"owner","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],"tui_o":{"writer":{"channels":[channel]}}})).unwrap();
        let _selection =
            cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
            fx.pool.clone(),
        ));
        let row = fx.row().await;
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_deadline=NOW()-INTERVAL '1 second' WHERE id=$1").bind(row.id).execute(&fx.pool).await.unwrap();
        spawn(&shared, &ProviderKind::Claude);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if cutover::boot_snapshot()
                    .unwrap()
                    .execution(channel)
                    .is_some_and(|view| view.permit.is_ok_and(|permit| permit.executor == "mac-b"))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("healthy peer must acquire execution without old Mac's worker or end ACK");
        let old = fx.row().await;
        assert_eq!(old.routing_cleanup_state, "pending");
        let deferred: bool = sqlx::query_scalar(
            "SELECT routing_cleanup_deferred FROM intake_session_owners WHERE id=$1",
        )
        .bind(old.id)
        .fetch_one(&fx.pool)
        .await
        .unwrap();
        assert!(deferred);
        assert!(
            cleanup::due(&fx.pool, "claude", "mac-b")
                .await
                .unwrap()
                .is_empty(),
            "healthy peer must not obtain physical end work for the other Mac"
        );
    }

    const DESTINATION: u64 = 8339401;

    enum BootFault {
        None,
        Sessions,
        Directory,
    }

    async fn restart(body: &str, sent_footer: bool, fault: BootFault) {
        let root = crate::config::TestRuntimeRootGuard::new();
        assert!(!crate::services::agy_acp::ENABLED.load(Ordering::Relaxed));
        let turn = Scenario::new(root.path(), DESTINATION, 8339402, body, None);
        let posts = Arc::new(Mutex::new(Vec::new()));
        let seen = posts.clone();
        let server = axum::Router::new().fallback(axum::routing::any(move |method: axum::http::Method, uri: axum::http::Uri, bytes: axum::body::Bytes| {
            let seen = seen.clone();
            async move {
                let author = json!({"id":"42","username":"bot","discriminator":"0001","bot":true,"avatar":null});
                if uri.path().ends_with("/users/@me") {
                    return axum::Json(author);
                }
                assert!(uri.path().ends_with(&format!("/channels/{DESTINATION}/messages")));
                let mut posts = seen.lock().unwrap();
                let mut message = json!({
                    "id":"8000", "channel_id":DESTINATION.to_string(),"content":"prior",
                    "author":author,"timestamp":"2026-11-02T00:00:00+00:00","edited_timestamp":null,
                    "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
                    "attachments":[],"embeds":[],"pinned":false,"type":0
                });
                if method == axum::http::Method::GET {
                    return axum::Json(json!([message]));
                }
                assert_eq!(method, axum::http::Method::POST);
                let payload: Value = serde_json::from_slice(&bytes).unwrap();
                posts.push(payload["content"].as_str().unwrap().to_owned());
                message["content"] = payload["content"].clone();
                message["embeds"] = payload["embeds"].clone();
                message["id"] = json!((9000 + posts.len()).to_string());
                axum::Json(message)
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build(),
        );
        let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let port = GatewayPort::new(http.clone(), 42);
        let mut expected: Vec<_> = turn.plan.body.iter().map(|p| p.payload.clone()).collect();
        assert!(sent_footer || expected.len() > 1);
        turn.prepare(&port).await;
        for _ in 1..(expected.len() * 2 + if sent_footer { 3 } else { 0 }) {
            assert!(turn.advance(&port).await);
        }
        if sent_footer {
            expected.push(DONE_FOOTER.into());
        }
        assert_eq!(*posts.lock().unwrap(), expected);
        drop(port);
        let _rest = rest_for_test(http);
        let provider = ProviderKind::Antigravity;
        let database = match fault {
            BootFault::Sessions => Some(Fixture::with_native(DESTINATION + 100, None).await),
            _ => None,
        };
        let restored = database.as_ref().map(|fx| &fx.pool);
        let mut shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(restored.cloned());
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let gate = crate::services::tui_o::ownership::gate(provider.as_str());
        gate.acquired();
        if let Some(pool) = restored {
            let offline = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy_with((*pool.connect_options()).clone());
            offline.close().await;
            super::super::owner_execution::prepare(&provider, Some(&offline)).await;
            assert!(
                inflight::removal::discover_before_reap(Some(&offline), &provider)
                    .await
                    .is_err()
            );
            assert_eq!(
                inflight::removal::recorded_journals().len(),
                1,
                "session DB failure hid the journal"
            );
            refresh_writers(&shared, &provider, None).await;
        } else if matches!(fault, BootFault::Directory) {
            let dir = root.path().join("o_store");
            let offline = root.path().join("offline");
            std::fs::rename(&dir, &offline).unwrap();
            std::os::unix::fs::symlink(&offline, &dir).unwrap();
            assert!(
                inflight::removal::discover_before_reap(None, &provider)
                    .await
                    .is_err()
            );
            std::fs::remove_file(&dir).unwrap();
            std::fs::rename(&offline, &dir).unwrap();
            refresh_writers(&shared, &provider, None).await;
        } else {
            super::super::owner_execution::prepare(&provider, None).await;
            start_recorded(&shared, &provider)
                .expect("boot found a pending journal")
                .await
                .unwrap();
        }
        assert!(start_recorded(&shared, &provider).is_none());
        gate.lost();
        if !sent_footer {
            expected.push(DONE_FOOTER.into());
        }
        assert_eq!(
            posts.lock().unwrap().len(),
            expected.len(),
            "only the outstanding footer may be sent"
        );
        assert_eq!(
            *posts.lock().unwrap(),
            expected,
            "only the outstanding footer may be sent"
        );
        assert!(turn.complete(), "rowless delivery was never resumed");
        task.abort();
    }

    #[tokio::test]
    async fn discover_orphan_journal_with_real_port() {
        let _drain = crate::services::stream_json_cli::child_ownership::drain_for_restart()
            .await
            .unwrap();
        restart("already posted", true, BootFault::None).await;
    }

    #[tokio::test]
    async fn rowless_journal_discovery_survives_session_db_failure() {
        restart(&"rowless answer ".repeat(180), false, BootFault::Sessions).await;
    }

    #[tokio::test]
    async fn rowless_journal_discovery_reopens_after_directory_failure() {
        restart("posted before outage", true, BootFault::Directory).await;
    }

    #[tokio::test]
    async fn restart_after_long_send_debt_clear_before_terminal_mirror_does_not_repost() {
        restart(&"긴 답입니다.\n".repeat(750), false, BootFault::None).await;
    }

    #[tokio::test]
    async fn acp_off_without_journals_preserves_existing_provider_routes() {
        use crate::services::discord::krx_tui_o_test_host::repost_io_support::Mock;
        use crate::services::tui_o::cutover::intake_route::{IntakeRoute, route};
        let root = crate::config::TestRuntimeRootGuard::new();
        let mock = Mock::start(vec![]).await;
        let _rest = rest_for_test(Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(mock.base.clone())
                .ratelimiter_disabled(true)
                .build(),
        ));
        assert!(!crate::services::agy_acp::ENABLED.load(Ordering::Relaxed));
        for provider in [
            ProviderKind::Antigravity,
            ProviderKind::Claude,
            ProviderKind::Codex,
        ] {
            let mut shared = make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
            assert_eq!(
                route(provider.as_str(), DESTINATION),
                IntakeRoute::Unselected
            );
            super::super::owner_execution::prepare(&provider, None).await;
            refresh_writers(&shared, &provider, Some(&TuiOConfig::default())).await;
            assert_eq!(
                route(provider.as_str(), DESTINATION),
                IntakeRoute::Unselected
            );
            assert!(shared.mailbox_peek(ChannelId::new(DESTINATION)).is_none());
        }
        assert!(mock.requests().is_empty());
        assert!(!root.path().join("o_store").exists());
    }
}
