use super::owner_execution::Settled;
use crate::logging::pg_census;
use crate::services::chat::pg_wakeup::{self, Topic};
use crate::services::chat::*;
use crate::services::claude_tui::hook_relay::failure_sweep;
use crate::services::cluster::intake_router_hook::owner_record::cleanup;
use crate::services::turn_orchestrator::queued_head::v2_types::DriveBlock;
use std::collections::HashSet;
use std::sync::Mutex;
use tokio::time::{self, Instant};
use tracing::Instrument as _;

pub async fn idle_inputs(
    registry: &status::HealthRegistry,
    channels: std::collections::BTreeSet<u64>,
) -> Option<Vec<tokio::sync::OwnedRwLockWriteGuard<()>>> {
    let entries = registry.provider_entries_snapshot().await;
    let mut gates = Vec::new();
    let mut locked = HashSet::new();
    for entry in entries {
        for &id in &channels {
            let gate = entry.shared.dispatch.admission_gate(id);
            if locked.insert(Arc::as_ptr(&gate) as usize) {
                gates.push(gate.try_write_owned().ok()?);
            }
            let channel = ChannelId::new(id);
            if let Some(mailbox) = entry.shared.observed_mailbox(channel).await.ok()?
                && (mailbox.cancel_token.is_some()
                    || mailbox.holds_input()
                        && !mailbox.v2_front.is_some_and(|front| {
                            matches!(front.blocked, None | Some(DriveBlock::RetryWait))
                        }))
            {
                return None;
            }
        }
    }
    use crate::services::tui_o::writer::host;
    let writers = host::process_readiness();
    for &id in &channels {
        if writers.undelivered(id).is_some()
            && !matches!(host::no_debt(id, &[]).await, Ok((None | Some(0), None)))
        {
            return None;
        }
    }
    Some(gates)
}

pub(in crate::services::chat) fn spawn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    tick: Duration,
    start_worker: impl Fn() -> bool + Send + 'static,
) {
    let mut started = start_worker();
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    let shared = shared.clone();
    let provider = provider.clone();
    let running = Arc::new(Mutex::new(HashSet::new()));
    #[cfg(unix)]
    crate::services::resident_loops::spawn_resident(
        format!("{}:external_settle", provider.as_str()),
        settle_external(shared.clone(), pool.clone(), provider.clone()),
    );
    crate::services::resident_loops::spawn_resident(
        format!("{}:owner_cleanup", provider.as_str()),
        async move {
            let mut wake = pg_wakeup::subscribe(&pool, Topic::OwnerControl);
            let mut configs = crate::config_live_reload::subscribe();
            let mut cadence = ControlCadence::default();
            let mut applied = std::sync::Weak::new();
            let maintenance = local_control(&shared, &provider);
            tokio::pin!(maintenance);
            loop {
                let periodic = tokio::select! {
                    biased;
                    () = &mut maintenance => return,
                    Ok(()) = configs.changed() => false,
                    () = wake.changed() => false,
                    () = time::sleep_until(cadence.deadline()), if cadence.idle.is_some() => false,
                    () = time::sleep(tick) => true,
                };
                let busy = !running.lock().unwrap_or_else(|p| p.into_inner()).is_empty();
                let config = crate::config_live_reload::current();
                if let Some(config) = &config
                    && !std::ptr::eq(applied.as_ptr(), Arc::as_ptr(config))
                    && let Some(registry) = shared.health_registry()
                    && crate::services::tui_o::channel_policy::reconcile_channels(config, |ids| {
                        idle_inputs(&registry, ids)
                    })
                    .await
                {
                    let bots = crate::services::chat::agentdesk_config::resolve_discord_bot_configs(
                        config,
                    );
                    if let Some(bot) = bots.into_iter().find(|bot| {
                        bot.provider.as_ref().unwrap_or(&ProviderKind::Claude) == &shared.provider
                            && crate::utils::discord::discord_token_hash(&bot.token)
                                == shared.token_hash
                    }) {
                        let mut settings = shared.settings.write().await;
                        settings.allowed_channel_ids =
                            bot.auth.allowed_channel_ids.unwrap_or_default();
                        settings.require_mention_channel_ids =
                            bot.auth.require_mention_channel_ids.unwrap_or_default();
                    }
                    started = started || start_worker();
                    applied = Arc::downgrade(config);
                    cadence.idle = None;
                }
                let tui_o = config
                    .as_ref()
                    .map(|config| crate::services::tui_o::channel_policy::tui_o_of(config));
                if periodic
                    && !busy
                    && !pool.is_closed()
                    && let Some((until, settled)) = &cadence.idle
                    && Instant::now() < *until
                    && settled.unchanged(&shared, &provider, tui_o.is_some()).await
                {
                    continue;
                }
                wake.begin_read();
                let control = cadence
                    .advance_control(&pool, provider.as_str(), busy, || {
                        crate::db::postgres::background_should_yield(&pool)
                    })
                    .await;
                let settled = refresh_writers(&shared, &provider, tui_o).await;
                let configured = crate::services::tui_o::cutover::boot_snapshot()
                    .and_then(|s| s.configured_id().map(str::to_owned));
                let Some(keep_active) = control else {
                    continue;
                };
                let Ok(local) =
                    super::instance::local_id(configured.as_deref(), Duration::from_secs(10)).await
                else {
                    continue;
                };
                let (rows, scheduled) = match tokio::time::timeout(
                    Duration::from_secs(3),
                    cleanup::schedule(&pool, provider.as_str(), &local)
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
                cadence.finish_control(keep_active || scheduled || !rows.is_empty(), settled);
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

pub(in crate::services::chat) const TICK: Duration = Duration::from_secs(2);
#[cfg(unix)]
const EXTERNAL_SETTLE: Duration = Duration::from_secs(10);
const MAX_PRESSURE_SKIPS: u32 = 3;

#[cfg(unix)]
async fn settle_external(shared: Arc<SharedData>, pool: sqlx::PgPool, provider: ProviderKind) {
    loop {
        time::sleep(EXTERNAL_SETTLE).await;
        crate::services::chat::external_sessions::settle_ended(&shared, &pool, &provider, None)
            .await;
    }
}

async fn local_control(shared: &SharedData, provider: &ProviderKind) {
    loop {
        time::sleep(TICK).await;
        let marker_provider = match provider {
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
        publish_routing_owner(shared, provider).await;
    }
}

#[derive(Default)]
struct ControlCadence {
    idle: Option<(Instant, Settled)>,
    pressure_skips: u32,
}

impl ControlCadence {
    fn deadline(&self) -> Instant {
        self.idle
            .as_ref()
            .map_or_else(Instant::now, |(until, _)| *until)
    }

    fn control_due(&mut self, busy: bool, pressured: impl FnOnce() -> bool) -> bool {
        self.idle = None;
        if !busy && self.pressure_skips < MAX_PRESSURE_SKIPS && pressured() {
            self.pressure_skips += 1;
            return false;
        }
        self.pressure_skips = 0;
        true
    }

    fn finish_control(&mut self, keep_active: bool, settled: Option<Settled>) {
        self.idle = settled
            .filter(|_| !keep_active)
            .map(|state| (Instant::now() + pg_wakeup::FALLBACK, state));
    }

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
        let result = cleanup::advance_pending(pool, provider)
            .instrument(pg_census::path("owner_cleanup.advance_pending"))
            .await;
        let held = match result {
            Ok(held) => held,
            Err(error) => {
                tracing::warn!(%error, "stored owner transition remains pending");
                true
            }
        };
        Some(busy || held)
    }
}

pub async fn refresh_writers(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&crate::services::tui_o::shadow::tap::TuiOConfig>,
) -> Option<Settled> {
    let settled =
        super::owner_execution::refresh_on(provider, shared.pg_pool.as_ref(), |channel| {
            queue::input_owner::closed::wake_waiting_owner(shared, channel)
        })
        .instrument(pg_census::path("owner_cleanup.execution_refresh"))
        .await;
    (shared.runtime_ports.refresh_writers)(shared, provider, config).await;
    settled
}

pub(in crate::services::chat) async fn publish_routing_owner(
    shared: &SharedData,
    provider: &ProviderKind,
) {
    let rest = (shared.runtime_ports.prepare_owner)(shared).await;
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
    let response =
        crate::services::chat::actions::control::execution_cleanup::run(shared, &claimed).await;
    cleanup::respond(pool, &claimed, response).await?;
    cleanup::advance(pool, claimed.id).await?;
    Ok(())
}

#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "owner_cleanup/tests"]
pub mod tests {
    use super::*;
    use crate::services::chat::krx_session_host_test_host::hosted_termination_rig as hosted;
    use crate::services::cluster::intake_router_hook::owner_record::cleanup::tests::Fixture;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};

    #[tokio::test(start_paused = true)]
    async fn i8468_idle_owner_control_reads_back_off_and_resume_on_work() {
        let mut cadence = ControlCadence::default();
        cadence.finish_control(false, None);
        assert!(
            cadence.idle.is_none(),
            "missing authority cannot enter idle"
        );
        cadence.finish_control(true, Some(Settled::default()));
        assert!(cadence.idle.is_none(), "scheduled work cannot enter idle");
        cadence.finish_control(false, Some(Settled::default()));
        assert_eq!(cadence.deadline(), Instant::now() + Duration::from_secs(60));
        assert!(
            cadence.control_due(true, || false),
            "in-flight cleanup polls at once"
        );
        assert!(cadence.idle.is_none());
        assert!(
            !cadence.control_due(false, || true),
            "pool pressure yields the tick"
        );
    }

    pub async fn owner_cleanup_idle_wakes_on_authority_change_pg(
        name: &str,
        ports: crate::services::chat::shared_state::RuntimePorts,
    ) {
        use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
        if !cutover::test_override::isolated_binding_case(name) {
            return;
        }
        let channel = 73_369_323;
        let fx = Fixture::with_native(channel, None).await;
        let row = fx.row().await;
        let pending = row.routing_cleanup.pending;
        sqlx::query("UPDATE intake_outbox SET routing_state='superseded' WHERE id=$1")
            .bind(pending)
            .execute(&fx.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_state='ended' WHERE id=$1")
            .bind(row.id)
            .execute(&fx.pool)
            .await
            .unwrap();
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": "mac-a", "gateway_preferred_instance_id": "mac-b"},
            "agents": [{"id": "custody-agent", "name": "owner", "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}}],
            "tui_o": {"writer": {"channels": [channel]}}
        })).unwrap();
        let _selection =
            cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let shared = crate::services::chat::state::make_shared_data_for_tests_with_ports(
            Some(fx.pool.clone()),
            Arc::default(),
            ports,
        );
        let provider = ProviderKind::Claude;
        let view = || {
            cutover::boot_snapshot()
                .unwrap()
                .execution(channel)
                .unwrap()
                .permit
        };
        let mut hub = pg_wakeup::subscribe(&fx.pool, Topic::OwnerControl);
        await_within(hub.changed(), WAIT_CAP).await;
        let (dispatch, count) = pg_census::test_access::statement_census();
        let _capture = tracing::dispatcher::set_default(&dispatch);
        let reads = || {
            [
                "owner_cleanup.execution_authority",
                "owner_cleanup.advance_pending",
                "owner_cleanup.due",
            ]
            .map(&count)
        };
        let tick = Duration::from_millis(500);
        spawn(&shared, &provider, tick, || true);
        poll_within(
            async || {
                reads()
                    .iter()
                    .all(|&n| n != 0)
                    .then_some(())
                    .ok_or_else(|| format!("{:?}", reads()))
            },
            WAIT_CAP,
            "first complete control pass",
        )
        .await
        .unwrap();

        assert_eq!(view().unwrap().executor, "mac-a");
        let before = reads();
        sqlx::query(
            "UPDATE intake_outbox SET routing_state=routing_state,updated_at=NOW() WHERE id=$1",
        )
        .bind(pending)
        .execute(&fx.pool)
        .await
        .unwrap();
        let start = Instant::now();
        time::pause();
        time::sleep(tick * 5).await;
        time::resume();
        assert_eq!(reads(), before, "settled control issued idle SQL");
        let mut tx = fx.pool.begin().await.unwrap();
        sqlx::query("ALTER TABLE intake_session_owners DISABLE TRIGGER adk_owner_control_wakeup")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE intake_session_owners SET owner_instance_id='mac-b' WHERE id=$1")
            .bind(row.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("ALTER TABLE intake_session_owners ENABLE TRIGGER adk_owner_control_wakeup")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let silent = Instant::now();
        poll_within(
            async || {
                assert_eq!(reads(), before);
                (silent.elapsed() > tick)
                    .then_some(())
                    .ok_or_else(|| "muted wake".into())
            },
            WAIT_CAP,
            "no notification before fallback",
        )
        .await
        .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61).saturating_sub(start.elapsed())).await;
        tokio::time::resume();
        let bound = Duration::from_secs(2);
        poll_within(
            async || {
                (view().err().as_deref() == Some("channel execution owner is mac-b"))
                    .then_some(())
                    .ok_or_else(|| format!("{:?}", view()))
            },
            bound,
            "fallback observes a missed owner transfer",
        )
        .await
        .unwrap();

        let settle = async || {
            let mut seen = reads();
            let mut since = Instant::now();
            poll_within(
                async || {
                    if reads() != seen {
                        since = Instant::now();
                        seen = reads();
                    }
                    (since.elapsed() > tick + Duration::from_millis(250))
                        .then_some(())
                        .ok_or_else(|| format!("{seen:?}"))
                },
                WAIT_CAP,
                "control returns to idle",
            )
            .await
            .unwrap();
        };
        settle().await;
        sqlx::query("UPDATE intake_session_owners SET owner_instance_id='mac-a' WHERE id=$1")
            .bind(row.id)
            .execute(&fx.pool)
            .await
            .unwrap();
        poll_within(
            async || {
                (view()?.executor == "mac-a")
                    .then_some(())
                    .ok_or_else(|| "owner not restored".into())
            },
            bound,
            "owner change wakes execution",
        )
        .await
        .unwrap();

        settle().await;
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_state='pending',routing_cleanup_next=NOW() WHERE id=$1")
            .bind(row.id).execute(&fx.pool).await.unwrap();
        poll_within(
            async || {
                let state = fx.row().await.routing_cleanup_state;
                (state == "needs_operator").then_some(()).ok_or(state)
            },
            bound,
            "unbound cleanup wakes without a held delivery",
        )
        .await
        .unwrap();

        settle().await;
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_state='retry',routing_cleanup_next=NOW()+INTERVAL '1 second',routing_cleanup_seen=NULL WHERE id=$1")
            .bind(row.id).execute(&fx.pool).await.unwrap();
        poll_within(
            async || {
                let row = fx.row().await;
                (row.routing_cleanup_state == "needs_operator"
                    && row.routing_cleanup_seen.is_some())
                .then_some(())
                .ok_or(row.routing_cleanup_state)
            },
            Duration::from_secs(4),
            "scheduled retry survives an empty due set",
        )
        .await
        .unwrap();

        settle().await;
        sqlx::query("UPDATE intake_outbox SET routing_state='held' WHERE id=$1")
            .bind(pending)
            .execute(&fx.pool)
            .await
            .unwrap();
        poll_within(
            async || {
                let state: String =
                    sqlx::query_scalar("SELECT routing_state FROM intake_outbox WHERE id=$1")
                        .bind(pending)
                        .fetch_one(&fx.pool)
                        .await
                        .unwrap();
                (state == "admitted").then_some(()).ok_or(state)
            },
            bound,
            "held delivery wakes promotion",
        )
        .await
        .unwrap();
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

        let mut cadence = ControlCadence::default();
        cadence.finish_control(false, Some(Settled::default()));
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
                .advance_control(&fixture.pool, "claude", false, || panic!(
                    "forced pass is not a yield"
                ))
                .await,
            Some(true),
            "persistent pressure must allow a control pass within four ticks"
        );
        assert_eq!(routing_state().await.unwrap(), "admitted");
        assert!(
            cadence.idle.is_none(),
            "processing held work restores the active cadence"
        );
        assert!(
            cadence.control_due(true, || true),
            "an in-flight cleanup must be able to poll under pressure"
        );
    }

    pub fn owner_cleanup_actual_periodic_pass_waits_busy_and_resumes_without_input_pg(
        name: &str,
        ports: crate::services::chat::shared_state::RuntimePorts,
    ) {
        use crate::services::chat::input::test_fixture::hosted_postlude::{Selector, boot, bound};
        use crate::services::chat::session_termination::{
            OperatorTerminate, TerminationResult, terminate_explicit_session,
        };

        let channel = 73369320;
        let Some((rig, runtime)) = boot(name, channel, Selector::Absent) else {
            return;
        };
        runtime.block_on(async {
            let (fx, shared, key, _switches) = bound(&rig, channel, Selector::Absent, |pool| {
                crate::services::chat::state::make_shared_data_for_tests_with_ports(
                    pool,
                    Arc::default(),
                    ports,
                )
            })
            .await;
            let request = OperatorTerminate {
                session_key: key,
                execution_nonce: hosted::EXECUTION.into(),
            };
            assert_eq!(
                terminate_explicit_session(request, shared.clone(), &fx.pool).await,
                TerminationResult::Retired
            );
            periodic_pass(&rig, &fx, &shared, channel).await;
        });
    }

    async fn periodic_pass(
        rig: &hosted::P11TerminationRig,
        fx: &Fixture,
        shared: &Arc<SharedData>,
        channel: u64,
    ) {
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": hosted::NODE, "gateway_preferred_instance_id": "mac-b"},
            "agents": [{"id": "custody-agent", "name": "owner", "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}}],
            "tui_o": {"writer": {"channels": [channel]}}
        })).unwrap();
        let _selection =
            cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let pin = shared
            .session_transition_locks
            .lock(ChannelId::new(channel))
            .lock_owned()
            .await;
        spawn(shared, &ProviderKind::Claude, TICK, || true);
        tokio::time::sleep(Duration::from_secs(15)).await;
        let busy = fx.row().await;
        assert!(matches!(
            busy.routing_cleanup_state.as_str(),
            "busy" | "running"
        ));
        assert!(busy.routing_cleanup_seen.is_some());
        let active:String=sqlx::query_scalar("SELECT owner_instance_id FROM intake_session_owners WHERE provider='claude' AND raw_channel_id=$1 AND status='active'").bind(channel.to_string()).fetch_one(&fx.pool).await.unwrap();
        assert_eq!(
            active,
            hosted::NODE,
            "a responsive Busy operation must outlive the control deadline"
        );
        assert_eq!(busy.routing_cleanup_attempts, 0);
        rig.core.reachable(false);
        drop(pin);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if fx.row().await.routing_cleanup_state == "ended" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the resident loop must resume the original operation without new input");
        let ended = fx.row().await;
        assert_eq!(
            ended.routing_cleanup.operation,
            busy.routing_cleanup.operation
        );
        assert_eq!(rig.writes().len(), 1);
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
        crate::services::cluster::intake_router_hook::owner_record::output::tests::start_delivery(
            &fx.pool,
            row.id,
            ("mac-b", "periodic-fixture", "periodic-runtime"),
            &serde_json::json!({"native":"fresh-on-peer"}),
        )
        .await;
    }
    pub async fn owner_cleanup_healthy_peer_advances_without_old_end_ack_pg(
        name: &str,
        ports: crate::services::chat::shared_state::RuntimePorts,
    ) {
        if !cutover::test_override::isolated_binding_case(name) {
            return;
        }
        let channel = 73369321;
        let fx = Fixture::with_native(channel, None).await;
        let config:crate::config::Config=serde_json::from_value(serde_json::json!({"server":{},"cluster":{"enabled":true,"instance_id":"mac-b","gateway_preferred_instance_id":"mac-a"},"agents":[{"id":"custody-agent","name":"owner","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],"tui_o":{"writer":{"channels":[channel]}}})).unwrap();
        let _selection =
            cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let shared = crate::services::chat::state::make_shared_data_for_tests_with_ports(
            Some(fx.pool.clone()),
            Arc::default(),
            ports,
        );
        let row = fx.row().await;
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_deadline=NOW()-INTERVAL '1 second' WHERE id=$1").bind(row.id).execute(&fx.pool).await.unwrap();
        spawn(&shared, &ProviderKind::Claude, TICK, || true);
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
}
