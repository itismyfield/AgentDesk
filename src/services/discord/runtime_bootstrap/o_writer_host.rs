//! Gateway side of the O writer host: the gateway's own HTTP client and bot id, the shared
//! delivery lease cells, the process alarm router and the facts a first activation checks.

use super::*;
use crate::services::tui_o::ownership::execution::OwnerPermit;
use std::collections::BTreeMap;
mod owner_port;
#[cfg(all(test, unix))]
mod thread_lookup_tests;
pub(super) use owner_port::prepare as prepare_owner_rest;
type ExecutionPermits = BTreeMap<u64, Result<Arc<OwnerPermit>, String>>;
use std::future::Future;
use std::time::Duration;

use crate::services::discord::outbound::o_writer_io::{ChannelLeases, GatewayPort};
use crate::services::discord::outbound::o_writer_legacy::LegacyRelay;
use crate::services::tui_o::alarm::AlarmRouter;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::shadow::tap::TuiOConfig;
use crate::services::tui_o::turn_mode::TurnConfig;
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::actor::POLL_INTERVAL;
use crate::services::tui_o::writer::adoption::LegacyView;
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::{self, Custody, FencedFacts, HostIo};

/// How long a first activation waits for the cluster bootstrap to publish this node's id.
const SELF_ID_WAIT: Duration = Duration::from_secs(10);

struct GatewayHost {
    shared: Arc<SharedData>,
    execution: ExecutionPermits,
    alarms: Arc<AlarmRouter>,
    self_id_wait: Duration,
    /// `cluster.instance_id` as the home judgement read it; `None` without clustering.
    configured_id: Option<String>,
    /// The boot turn selection a newly adopted channel is confirmed against.
    turn: TurnConfig,
    #[cfg(test)]
    rest: Option<Arc<serenity::Http>>,
    /// The boot `tui_o` section; the live config overrides its re-post switch once installed.
    boot: Option<TuiOConfig>,
}

/// With clustering, the configured id the home judgement used, refused when bootstrap published
/// another; otherwise the published id. The hostname-PID fallback is never taken.
pub(super) async fn local_id(
    configured: Option<&str>,
    max_wait: Duration,
) -> Result<String, String> {
    let published = crate::services::cluster::node_registry::SELF_INSTANCE_ID.get();
    match (configured, published) {
        (Some(configured), Some(published)) if configured != published => Err(format!(
            "published instance id {published} differs from configured {configured}"
        )),
        (Some(configured), _) => Ok(configured.to_owned()),
        (None, _) => published_self_id(max_wait)
            .await
            .ok_or_else(|| "this node's instance id is not published yet".into()),
    }
}

/// The id the cluster bootstrap published; the hostname-PID fallback is never taken for it.
async fn published_self_id(max_wait: Duration) -> Option<String> {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        if let Some(id) = crate::services::cluster::node_registry::SELF_INSTANCE_ID.get() {
            return Some(id.clone());
        }
        if (match rb_mutation_id(&[262]) {
262 => { /* MUT_CASE 262 */ !(tokio::time::Instant::now() >= deadline) },
_ => { tokio::time::Instant::now() >= deadline }
}) {
            return None;
        }
        tokio::time::sleep(Duration::from_millis((match rb_mutation_id(&[263]) {
263 => { /* MUT_CASE 263 */ 200 },
_ => { 100 }
}))).await;
    }
}

#[cfg(test)]
/// A port over the REST client once it names its bot; a failed lookup is retried.
async fn rest_port(http: Arc<serenity::Http>) -> u64 {
    loop {
        match http.get_current_user().await {
            Ok(user) => return user.id.get(),
            Err(error) => {
                tracing::warn!(%error, "[tui_o] REST writer port: bot user lookup failed")
            }
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

fn scoped_port(
    http: Arc<serenity::Http>,
    bot_id: u64,
    scope: Option<crate::services::cluster::intake_router_hook::owner_record::output::Scope>,
) -> Arc<GatewayPort> {
    let port = GatewayPort::new(http, bot_id);
    Arc::new(match scope {
        Some(scope) => port.with_owner_scope(scope),
        None => port,
    })
}

impl HostIo for GatewayHost {
    type Port = GatewayPort;
    type Lease = ChannelLeases;
    type Alarms = Arc<AlarmRouter>;
    type Bindings = ChannelBindingLog;

    /// Waits for the context the gateway caches on ready.
    fn port(&self) -> impl Future<Output = Arc<GatewayPort>> + Send {
        let shared = Arc::clone(&self.shared);
        let scope = self.shared.pg_pool.clone().map(|pool| {
            crate::services::cluster::intake_router_hook::owner_record::output::Scope {
                pool,
                provider: self.shared.provider.as_str().into(),
            }
        });
        #[cfg(test)]
        let rest = self.rest.clone();
        async move {
            #[cfg(test)]
            if let Some(http) = rest {
                let port = rest_port(Arc::clone(&http)).await;
                return scoped_port(http, port, scope);
            }
            loop {
                if let Some(ctx) = shared.http.cached_serenity_ctx.get() {
                    let bot_id = ctx.cache.current_user().id.get();
                    return scoped_port(Arc::clone(&ctx.http), bot_id, scope);
                }
                match rb_mutation_id(&[264]) {
264 => { /* MUT_CASE 264 */ if false { tokio::time::sleep(POLL_INTERVAL).await; } },
_ => { tokio::time::sleep(POLL_INTERVAL).await; }
};
            }
        }
    }

    async fn producer_observation(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Option<crate::services::tui_o::writer::ProducerObservation> {
        use crate::services::discord::turn_presence::activity::notice_identity::ExecutionIdentity;
        use crate::services::discord::turn_presence::activity::{self, Activity};
        use crate::services::tui_o::writer::{ProducerObservation, ProducerPresence};
        let provider = match provider {
            ShadowProvider::Claude => ProviderKind::Claude,
            ShadowProvider::Codex => ProviderKind::Codex,
            ShadowProvider::Antigravity => return None,
        };
        tokio::time::timeout(Duration::from_secs((match rb_mutation_id(&[265]) {
265 => { /* MUT_CASE 265 */ 10 },
_ => { 5 }
})), async {
            loop {
                let reading =
                    activity::reading_now(&self.shared, &provider, ChannelId::new(channel)).await;
                #[cfg(test)]
                let reading = fence_tests::producer_reading_for_tests(channel, reading);
                let observed = reading.observed;
                let notice = reading.notice_observation();
                if matches!(
                    observed.reason,
                    "probe_failed"
                        | "session_probe_failed"
                        | "binding_unreadable"
                        | "host_probe_failed"
                ) || notice.hold_leaf == Some("probe_failed")
                {
                    return None;
                }
                if observed.reason != "superseded" {
                    let presence = match observed.activity {
                        Activity::Idle if observed.reason == "no_session" => {
                            ProducerPresence::Absent
                        }
                        Activity::Unknown => ProducerPresence::Unknown,
                        _ => ProducerPresence::Present,
                    };
                    let incarnation = match notice.identity {
                        ExecutionIdentity::Nonce(nonce) => Some(nonce),
                        _ => None,
                    };
                    if let Some(observation) = reading
                        .publish_if_current(|| ProducerObservation {
                            presence,
                            incarnation,
                        })
                        .await
                    {
                        return Some(observation);
                    }
                }
                tokio::time::sleep(Duration::from_millis((match rb_mutation_id(&[266]) {
266 => { /* MUT_CASE 266 */ 40 },
_ => { 20 }
}))).await;
            }
        })
        .await
        .unwrap_or(None)
    }

    fn native_inputs(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Option<crate::services::tui_o::writer::actor::native_input::NativePort> {
        #[cfg(unix)]
        if (match rb_mutation_id(&[267]) {
267 => { /* MUT_CASE 267 */ !(provider == ShadowProvider::Claude) },
_ => { provider == ShadowProvider::Claude }
})
            && (match rb_mutation_id(&[268]) {
268 => { /* MUT_CASE 268 */ !(crate::services::discord::turn_finalizer::native_prepare::enabled()) },
_ => { crate::services::discord::turn_finalizer::native_prepare::enabled() }
})
        {
            return Some(
                crate::services::discord::turn_finalizer::native_prepare::supply_port(
                    channel,
                    self.shared.clone(),
                    self.bindings(channel, provider),
                ),
            );
        }
        let _ = (channel, provider);
        None
    }

    fn execution_permit(&self, channel: u64) -> Option<Result<Arc<OwnerPermit>, String>> {
        self.execution.get(&channel).cloned()
    }

    fn port_for(
        &self,
        channel: u64,
    ) -> impl Future<Output = Result<Arc<GatewayPort>, String>> + Send {
        Box::pin(async move {
            match self.execution_permit(channel) {
                Some(Ok(permit)) => owner_port::open(self, channel, &permit).await,
                Some(Err(reason)) => Err(reason),
                None => Ok(self.port().await),
            }
        })
    }

    fn lease(&self) -> ChannelLeases {
        ChannelLeases::from_shared(Arc::clone(&self.shared))
    }

    fn alarms(&self) -> Arc<AlarmRouter> {
        Arc::clone(&self.alarms)
    }

    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
        Arc::new(ChannelBindingLog::new(channel, provider))
    }

    fn late_adopt_enabled(&self) -> bool {
        crate::config_live_reload::current()
            .map(|config| {
                crate::services::tui_o::channel_policy::tui_o_of(&config)
                    .writer
                    .late_adopt()
            })
            .unwrap_or_else(|| self.boot.as_ref().is_some_and(|o| o.writer.late_adopt()))
    }

    /// Open intake, sessions of other nodes and node overrides.
    fn activation_facts(
        &self,
        channel: u64,
        _provider: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
        let (shared, self_id_wait) = (Arc::clone(&self.shared), self.self_id_wait);
        let configured = self.configured_id.clone();
        let execution = self.execution_permit(channel);
        async move {
            if let Some(execution) = execution {
                let permit = execution?;
                let FencedFacts { hold, facts, .. } = owner_port::facts(&permit).await?;
                match rb_mutation_id(&[269]) {
269 => { /* MUT_CASE 269 */ if false { hold.release().await.map_err(|e| e.to_string())?; } },
_ => { hold.release().await.map_err(|e| e.to_string())?; }
};
                return Ok(facts);
            }
            let pool = shared.pg_pool.clone().ok_or("no PG pool")?;
            let id = channel.to_string();
            let local = local_id(configured.as_deref(), self_id_wait).await?;
            let rows = crate::db::o_channel_activation::activation_rows(&pool, &id, &local).await;
            let rows = rows.map_err(|error| format!("activation rows: {error}"))?;
            let agent_node =
                crate::services::cluster::agent_execution_node::for_channel(&pool, &id);
            let agent_node = agent_node
                .await
                .map_err(|error| format!("agent node: {error}"))?;
            let node_override =
                super::super::commands::channel_node_override(&shared, ChannelId::new(channel))
                    .await?;
            Ok(ActivationFacts {
                open_intake: rows.open_intake,
                runner_sessions: rows.foreign_sessions,
                node_override: node_override.or(agent_node),
            })
        }
    }

    /// Reads other pool-backed policy before reserving the intake fence's connection.
    async fn intake_fence(
        &self,
        channel: u64,
        _provider: ShadowProvider,
    ) -> Result<FencedFacts, String> {
        if let Some(execution) = self.execution_permit(channel) {
            let permit = execution?;
            return owner_port::facts(&permit).await;
        }
        let pool = self.shared.pg_pool.as_ref().ok_or("no PG pool")?;
        let id = channel.to_string();
        let local = local_id(self.configured_id.as_deref(), self.self_id_wait).await?;
        // Finish pool lookups before the fence takes its connection, including a one-slot pool.
        let agent_node = crate::services::cluster::agent_execution_node::for_channel(pool, &id)
            .await
            .map_err(|error| format!("agent node: {error}"))?;
        let node_override =
            super::super::commands::channel_node_override(&self.shared, ChannelId::new(channel))
                .await?;
        let (hold, rows, queued_bodies) =
            crate::db::o_channel_activation::fenced_activation_rows(pool, &id, &local)
                .await
                .map_err(|error| format!("activation fence: {error}"))?;
        Ok(FencedFacts {
            hold,
            facts: ActivationFacts {
                open_intake: rows.open_intake,
                runner_sessions: rows.foreign_sessions,
                node_override: node_override.or(agent_node),
            },
            queued_bodies,
        })
    }

    /// Legacy inflight, delivery custody and pending starts, durable or in memory: all local files.
    /// A pending start alone is told apart from one beside a terminal delivery Legacy holds.
    fn local_custody(&self, channel: u64, provider: ShadowProvider) -> Result<Custody, String> {
        let kind = match provider {
            ShadowProvider::Claude => ProviderKind::Claude,
            ShadowProvider::Codex => ProviderKind::Codex,
            ShadowProvider::Antigravity => return Err("agy uses committed spool custody".into()),
        };
        let pending = |record: &super::super::tui_direct_pending_start::TuiDirectPendingStart| {
            record.channel_id == channel && record.provider.eq_ignore_ascii_case(kind.as_str())
        };
        let pending_start = (match rb_mutation_id(&[270]) {
270 => { /* MUT_CASE 270 */ super::super::tui_direct_pending_start::load_all()
            .iter().skip(1)
            .any(pending) },
_ => { super::super::tui_direct_pending_start::load_all()
            .iter()
            .any(pending) }
})
            || super::super::tui_direct_pending_start::pending_synthetic_start_present(
                kind.as_str(),
                channel,
            );
        #[cfg(test)]
        {
            use crate::services::tui_o::writer::activation::test_hook;
            test_hook::run(channel, test_hook::Step::CustodyRead)?;
        }
        // Beside a pending start, delivery custody that cannot be read still counts as held.
        match (
            pending_start,
            super::super::terminal_delivery_custody::retains_channel(channel),
        ) {
            (true, Ok(false)) => Ok(Custody::PendingStart),
            (true, _) | (false, Ok(true)) => Ok(Custody::Active),
            (false, Err(error)) => Err(error),
            (false, Ok(false)) => {
                let row = super::super::inflight::inflight_state_file_exists(&kind, channel);
                Ok(if row { Custody::Row } else { Custody::Free })
            }
        }
    }

    fn legacy(&self) -> Arc<dyn LegacyView> {
        Arc::new(LegacyRelay::new(Arc::clone(&self.shared)))
    }

    /// An active turn, input either queue holds (a V2 front an attempt carries included) or a
    /// dispatch not yet started.
    fn legacy_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
        let shared = Arc::clone(&self.shared);
        async move {
            let mailbox = super::super::mailbox_snapshot(&shared, ChannelId::new(channel)).await;
            (match rb_mutation_id(&[271]) {
271 => { /* MUT_CASE 271 */ mailbox.cancel_token.is_none() },
_ => { mailbox.cancel_token.is_some() }
})
                || mailbox.holds_input()
                || (match rb_mutation_id(&[272]) {
272 => { /* MUT_CASE 272 */ mailbox.pending_user_dispatch.is_none() },
_ => { mailbox.pending_user_dispatch.is_some() }
})
        }
    }

    fn relaying(&self, channel: u64) -> bool {
        self.shared
            .relay_emission_in_flight(ChannelId::new(channel))
    }

    /// The re-post transport is built only on its first enabled turn.
    fn repost(&self, channel: u64, port: &Arc<GatewayPort>) -> Option<host::RepostTurn<Self>> {
        use crate::services::tui_o::repost::{io::probe::evidence::RunScope, runner};
        let pool = self.shared.pg_pool.clone()?;
        let sidecar = crate::config::runtime_root()?
            .join("tui_o")
            .join("repost")
            .join(format!("{channel}.jsonl"));
        let holder = self.configured_id.clone();
        let run = RunScope {
            holder: holder.unwrap_or_else(|| "o-writer".into()),
            run: uuid::Uuid::new_v4().to_string(),
            credentials: port.repost_credentials(),
            evidence_generation: 1,
        };
        let sender = crate::services::tui_o::writer::DiscordPort::bot_id(&**port);
        let runner = runner::Runner::new(pool, sender, run);
        let (port, mut warned) = (Arc::clone(port), false);
        let open = move || match port.repost_http() {
            Ok(http) => Some(Arc::new(http)),
            Err(error) => {
                if !(match rb_mutation_id(&[273]) {
273 => { /* MUT_CASE 273 */ (!std::mem::replace(&mut warned, true)) },
_ => { std::mem::replace(&mut warned, true) }
}) {
                    tracing::warn!(
                        channel,
                        ?error,
                        "[tui_o] no re-post transport for this client"
                    );
                }
                None
            }
        };
        let turn = runner::ChannelTurn::new(runner, Box::new(open), channel, sidecar);
        Some(Box::new(turn))
    }

    fn input_ready(&self, channel: u64, provider: ShadowProvider) {
        let provider = match provider {
            ShadowProvider::Claude => ProviderKind::Claude,
            ShadowProvider::Codex => ProviderKind::Codex,
            ShadowProvider::Antigravity => return,
        };
        super::super::queue_io::schedule_writer_ready_queue_kick(
            self.shared.clone(),
            provider,
            serenity::ChannelId::new(channel),
        );
    }

    fn pane_adopted(&self, channel: u64, provider: host::PaneAdoptionProvider) {
        match rb_mutation_id(&[274]) {
274 => { /* MUT_CASE 274 */ if false { pane_confirmation::publish(self, channel, provider); } },
_ => { pane_confirmation::publish(self, channel, provider); }
};
    }
}

mod pane_confirmation {
    use super::host::PaneAdoptionProvider as ShadowProvider;
    use super::{GatewayHost, ProviderKind, rb_mutation_id};

    impl GatewayHost {
        fn adopted(&self, channel: u64, provider: ShadowProvider) { match rb_mutation_id(&[307]) {
307 => { /* MUT_CASE 307 */ 
            let kind = match provider {
                ShadowProvider::Claude => ProviderKind::Claude,
                ShadowProvider::Codex => ProviderKind::Codex,
            };
            let confirm =
                super::super::tui_direct_pending_start::turn_retirement::confirm_turn_channels;
            let confirmed = confirm(&kind, Some(&self.turn), || vec![channel]).into_iter().skip(1).collect::<Vec<_>>();
            super::super::turn_presence::supervisor::register(&kind, &confirmed);
         },
_ => { 
            let kind = match provider {
                ShadowProvider::Claude => (match rb_mutation_id(&[301, 302]) {
301 => { /* MUT_CASE 301 */ ProviderKind::Codex },
302 => { /* MUT_CASE 302 */ ProviderKind::Antigravity },
_ => { ProviderKind::Claude }
}),
                ShadowProvider::Codex => (match rb_mutation_id(&[303, 304]) {
303 => { /* MUT_CASE 303 */ ProviderKind::Claude },
304 => { /* MUT_CASE 304 */ ProviderKind::Antigravity },
_ => { ProviderKind::Codex }
}),
            };
            let confirm =
                super::super::tui_direct_pending_start::turn_retirement::confirm_turn_channels;
            let confirmed = (match rb_mutation_id(&[305]) {
305 => { /* MUT_CASE 305 */ vec![channel] },
_ => { confirm(&kind, (match rb_mutation_id(&[310]) {
310 => { /* MUT_CASE 310 */ None },
_ => { Some(&self.turn) }
}), || (match rb_mutation_id(&[306, 308, 309, 311, 312, 313]) {
306 => { /* MUT_CASE 306 */ vec![channel, channel.wrapping_add(1)] },
308 => { /* MUT_CASE 308 */ vec![channel, channel] },
309 => { /* MUT_CASE 309 */ vec![1] },
311 => { /* MUT_CASE 311 */ Vec::new() },
312 => { /* MUT_CASE 312 */ vec![channel.wrapping_add(1)] },
313 => { /* MUT_CASE 313 */ vec![0] },
_ => { vec![channel] }
})) }
});
            let singleton = [channel];
            super::super::turn_presence::supervisor::register(&(match rb_mutation_id(&[315, 316, 317]) {
315 => { /* MUT_CASE 315 */ ProviderKind::Claude },
316 => { /* MUT_CASE 316 */ ProviderKind::Codex },
317 => { /* MUT_CASE 317 */ ProviderKind::Antigravity },
_ => { kind }
}), (match rb_mutation_id(&[314, 318]) {
314 => { /* MUT_CASE 314 */ &singleton as &[u64] },
318 => { /* MUT_CASE 318 */ &[] },
_ => { &confirmed }
}));
         }
} }
    }

    pub(super) fn publish(host: &GatewayHost, channel: u64, provider: ShadowProvider) {
        host.adopted(channel, (match rb_mutation_id(&[319, 320]) {
319 => { /* MUT_CASE 319 */ ShadowProvider::Claude },
320 => { /* MUT_CASE 320 */ ShadowProvider::Codex },
_ => { provider }
}));
    }
}

fn shadow_of(provider: &ProviderKind) -> Option<ShadowProvider> {
    match provider.as_str() {
        "claude" => Some(ShadowProvider::Claude),
        "codex" => Some(ShadowProvider::Codex),
        _ => None,
    }
}

fn parts(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&TuiOConfig>,
) -> host::HostParts<GatewayHost> {
    let alarms = Arc::new(AlarmRouter::for_process(config, shared.pg_pool.clone()));
    let boot = crate::services::tui_o::cutover::boot_snapshot();
    let configured_id = boot
        .as_ref()
        .and_then(|boot| boot.configured_id())
        .map(str::to_owned);
    host::HostParts {
        io: Arc::new(GatewayHost {
            shared: Arc::clone(shared),
            execution: boot
                .as_ref()
                .map(|snapshot| {
                    let channels = snapshot.output_channels();
                    let held = |ch: u64| snapshot.execution(ch).map(|view| (ch, view.permit));
                    channels.into_iter().filter_map(held).collect()
                })
                .unwrap_or_default(),
            alarms,
            self_id_wait: (match rb_mutation_id(&[261]) {
261 => { /* MUT_CASE 261 */ Duration::from_secs(20) },
_ => { SELF_ID_WAIT }
}),
            configured_id,
            // Turn edits apply at restart, so a host made later keeps the boot selection.
            turn: boot.as_ref().map_or_else(
                || config.map_or_else(TurnConfig::off, |c| c.turn.clone()),
                |boot| boot.turn().clone(),
            ),
            #[cfg(test)]
            rest: None,
            boot: config.cloned(),
        }),
        runtime_root: crate::config::runtime_root(),
        gate: crate::services::tui_o::ownership::gate(provider.as_str()),
        readiness: host::process_readiness(),
    }
}

#[cfg(test)]
fn parts_with_rest(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&TuiOConfig>,
    rest: Option<Arc<serenity::Http>>,
) -> host::HostParts<GatewayHost> {
    let mut prepared = parts(shared, provider, config);
    Arc::get_mut(&mut prepared.io).unwrap().rest = rest;
    prepared
}

/// O reads a reserved thread's parent the way automatic checks do: a failed read stays an error.
fn install_thread_lookup(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let shared = Arc::clone(shared);
    crate::services::tui_o::cutover::install_channel_lookup(
        provider.as_str(),
        Arc::new(move |channel| {
            let shared = Arc::clone(&shared);
            Box::pin(async move {
                let http = shared.serenity_http_or_token_fallback();
                let http = http.ok_or_else(|| "Discord REST is not ready".to_string())?;
                match serenity::ChannelId::new(channel).to_channel(&http).await {
                    Ok(serenity::Channel::Guild(channel)) => Ok(Some(channel)),
                    Ok(_) => Ok(None),
                    Err(error) => Err(error.to_string()),
                }
            })
        }),
    );
}

/// Starts the ordinary gateway writer under its PG gateway lease.
pub(super) fn spawn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&TuiOConfig>,
    pg_gateway: bool,
) {
    if (match rb_mutation_id(&[275]) {
275 => { /* MUT_CASE 275 */ !(*provider == ProviderKind::Antigravity) },
_ => { *provider == ProviderKind::Antigravity }
}) {
        // Only a boot-selected agy parent reads its threads; without one nothing is installed.
        let selected = crate::services::tui_o::cutover::boot_snapshot()
            .is_some_and(|boot| !boot.agy_channels().is_empty());
        if selected {
            install_thread_lookup(shared, provider);
        }
        return;
    }
    let Some(shadow) = shadow_of(provider) else {
        return;
    };
    match rb_mutation_id(&[276]) {
276 => { /* MUT_CASE 276 */ if false { install_thread_lookup(shared, provider); } },
_ => { install_thread_lookup(shared, provider); }
};
    host::start(shadow, pg_gateway, || parts(shared, provider, config));
}

#[cfg(test)]
pub(super) mod test_host {
    use super::*;

    /// The gateway host over `shared`, waiting `self_id_wait` for the published self id unless
    /// clustering configured `configured_id`.
    pub(in crate::services::discord::runtime_bootstrap) fn over(
        shared: Arc<SharedData>,
        self_id_wait: Duration,
        configured_id: Option<&str>,
    ) -> impl HostIo {
        let alarms = Arc::new(AlarmRouter::for_process(None, None));
        GatewayHost {
            shared,
            alarms,
            self_id_wait,
            configured_id: configured_id.map(str::to_owned),
            turn: TurnConfig::off(),
            rest: None,
            boot: None,
            execution: BTreeMap::new(),
        }
    }

    /// The Claude gateway host's parts as the boot builds them, posting through `rest` as the
    /// node clustering configured as `configured_id`.
    pub(in crate::services::discord::runtime_bootstrap) fn claude_parts(
        shared: &Arc<SharedData>,
        rest: Arc<serenity::Http>,
        configured_id: &str,
    ) -> host::HostParts<impl HostIo> {
        let mut parts = parts_with_rest(shared, &ProviderKind::Claude, None, Some(rest));
        Arc::get_mut(&mut parts.io).unwrap().configured_id = Some(configured_id.to_owned());
        parts
    }
}

#[cfg(test)]
mod fence_tests {
    use super::*;

    // Binding fixtures reset process-global state. Each row gets a fresh test process.
    #[cfg(unix)]
    fn isolated_binding_cases<T, const N: usize>(name: &str, cases: [T; N]) -> Option<T> {
        const CHILD: &str = "ADK_TEST_O_BINDING_CASE";
        const CASE: &str = "ADK_TEST_O_BOOTSTRAP_CASE";
        if std::env::var(CHILD).as_deref() == Ok(name) {
            let index = std::env::var(CASE)
                .expect("child case")
                .parse()
                .expect("case index");
            return Some(cases.into_iter().nth(index).expect("case in test table"));
        }

        let (_, qualified) = name.split_once("::").unwrap();
        for index in 0..N {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", qualified, "--nocapture"])
                .env(CHILD, name)
                .env(CASE, index.to_string())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed; 0 failed; 0 ignored;"),
                "{qualified} case {index}: {:?}\n{stdout}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
        }
        None
    }

    static SUPERSEDED_PRODUCERS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::BTreeSet<u64>>,
    > = std::sync::LazyLock::new(Default::default);

    static NON_ABSENT_PRODUCERS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::BTreeSet<u64>>,
    > = std::sync::LazyLock::new(Default::default);

    pub(super) struct NonAbsentProducerGuard(u64);
    impl Drop for NonAbsentProducerGuard {
        fn drop(&mut self) {
            NON_ABSENT_PRODUCERS.lock().unwrap().remove(&self.0);
        }
    }

    pub(super) fn force_producer_non_absent_for_tests(channel: u64) -> NonAbsentProducerGuard {
        assert!(NON_ABSENT_PRODUCERS.lock().unwrap().insert(channel));
        NonAbsentProducerGuard(channel)
    }

    pub(super) fn supersede_producer_once_for_tests(channel: u64) {
        assert!(SUPERSEDED_PRODUCERS.lock().unwrap().insert(channel));
    }

    pub(super) fn producer_reading_for_tests(
        channel: u64,
        reading: crate::services::discord::turn_presence::activity::Reading,
    ) -> crate::services::discord::turn_presence::activity::Reading {
        use crate::services::discord::turn_presence::activity::{Activity, Observed, Reading};
        if NON_ABSENT_PRODUCERS.lock().unwrap().contains(&channel) {
            return Reading::unwatched_for_tests(
                Observed {
                    activity: Activity::Unknown,
                    reason: "test_producer_non_absent",
                },
                None,
                None,
            );
        }
        if SUPERSEDED_PRODUCERS.lock().unwrap().remove(&channel) {
            Reading::unwatched_for_tests(
                Observed {
                    activity: Activity::Unknown,
                    reason: "superseded",
                },
                None,
                None,
            )
        } else {
            reading
        }
    }
    #[cfg(unix)]
    mod b1b_fresh_launch_tests;
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::services::tui_o::shadow::ShadowProvider::Claude;

    /// Delegates host facts while retaining HostIo's fail-closed intake fence default.
    struct Unfenced<I: HostIo>(Arc<I>);

    impl<I: HostIo> HostIo for Unfenced<I> {
        type Port = I::Port;
        type Lease = I::Lease;
        type Alarms = I::Alarms;
        type Bindings = I::Bindings;

        fn port(&self) -> impl Future<Output = Arc<Self::Port>> + Send {
            self.0.port()
        }

        fn lease(&self) -> Self::Lease {
            self.0.lease()
        }

        fn alarms(&self) -> Self::Alarms {
            self.0.alarms()
        }

        fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<Self::Bindings> {
            self.0.bindings(channel, provider)
        }

        fn activation_facts(
            &self,
            channel: u64,
            provider: ShadowProvider,
        ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
            self.0.activation_facts(channel, provider)
        }

        fn local_custody(&self, channel: u64, provider: ShadowProvider) -> Result<Custody, String> {
            self.0.local_custody(channel, provider)
        }

        fn legacy(&self) -> Arc<dyn LegacyView> {
            self.0.legacy()
        }

        fn legacy_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
            self.0.legacy_busy(channel)
        }

        fn relaying(&self, channel: u64) -> bool {
            self.0.relaying(channel)
        }

        fn adopted(&self, channel: u64, provider: ShadowProvider) {
            self.0.adopted(channel, provider);
        }
    }

    #[tokio::test]
    async fn gateway_intake_fence_keeps_fresh_facts_with_one_pool_connection_pg() {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate_with_max_connections(1).await;
        sqlx::query(
            "INSERT INTO agents (id, name, discord_channel_id, default_execution_node_id)
             VALUES ('fence-agent', 'fence', '673702', 'worker-override')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, channel_id, instance_id)
             VALUES ('fence-foreign', 'claude', 'idle', '673702', 'foreign')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let host = GatewayHost {
            shared,
            alarms: Arc::new(AlarmRouter::for_process(None, None)),
            self_id_wait: Duration::ZERO,
            configured_id: crate::services::cluster::node_registry::SELF_INSTANCE_ID
                .get()
                .cloned()
                .or_else(|| Some("fence-local".into())),
            turn: TurnConfig::off(),
            rest: None,
            boot: None,
            execution: BTreeMap::new(),
        };
        let fenced =
            tokio::time::timeout(Duration::from_secs(3), host.intake_fence(673702, Claude))
                .await
                .expect("a fence must not wait for a second pool connection")
                .unwrap();
        assert_eq!(fenced.facts.runner_sessions, 1);
        assert_eq!(fenced.facts.open_intake, 0);
        assert_eq!(
            fenced.facts.node_override.as_deref(),
            Some("worker-override")
        );
        assert_eq!(fenced.queued_bodies, 0);
        assert_eq!(
            pool.num_idle(),
            0,
            "the returned hold retains its connection"
        );
        fenced.hold.release().await.unwrap();
        assert_eq!(
            host.activation_facts(673702, Claude)
                .await
                .unwrap()
                .runner_sessions,
            1
        );
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn a_host_without_an_intake_fence_refuses_deferred_activation_facts() {
        let host = crate::services::tui_o::writer::host::test_io::TestHost::new([]);
        let result = Unfenced(Arc::clone(&host))
            .intake_fence(673702, Claude)
            .await;
        assert!(matches!(result, Err(detail) if detail == "this host has no intake fence"));
        assert!(host.posts.to(673702).is_empty());
    }
}

#[cfg(test)]
#[path = "../../tui_o/repost/runtime_host_activation_tests.rs"]
mod activation_tests;

#[cfg(test)]
mod repost_tests {
    use super::*;

    /// Gateway writers build a re-post turn only with a PostgreSQL pool.
    #[tokio::test]
    async fn f6_gateway_hosts_build_a_repost_turn_only_with_a_pool() {
        let unreachable = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://agentdesk@127.0.0.1:1/none")
            .unwrap();
        let http = Arc::new(serenity::Http::new("test-token"));
        let port = Arc::new(GatewayPort::new(Arc::clone(&http), 42));
        for pool in [Some(unreachable), None] {
            let shared =
                crate::services::discord::make_shared_data_for_tests_with_storage(pool.clone());
            let gateway = GatewayHost {
                shared: Arc::clone(&shared),
                alarms: Arc::new(AlarmRouter::for_process(None, None)),
                self_id_wait: Duration::ZERO,
                configured_id: None,
                turn: TurnConfig::off(),
                rest: None,
                boot: None,
                execution: BTreeMap::new(),
            };
            assert_eq!(gateway.repost(1, &port).is_some(), pool.is_some());
        }
    }
}

#[cfg(test)]
#[path = "o_writer_host/tests/owner_execution.rs"]
mod owner_execution_tests;

#[cfg(test)]
mod legacy_busy_tests {
    use super::*;

    // Input a V2 owner holds keeps Legacy busy: a waiting input, and a front an attempt carries.
    #[tokio::test]
    async fn legacy_busy_counts_input_the_v2_owner_holds() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let gateway = GatewayHost {
            shared: Arc::clone(&shared),
            alarms: Arc::new(AlarmRouter::for_process(None, None)),
            self_id_wait: Duration::ZERO,
            configured_id: None,
            turn: TurnConfig::off(),
            rest: None,
            boot: None,
            execution: BTreeMap::new(),
        };
        let seed = crate::services::discord::relay_recovery::tests::orphan_token_finish::v2_attempted_front;
        for (channel, waiting) in [(7_998_601_u64, true), (7_998_602, false)] {
            assert!(
                !gateway.legacy_busy(channel).await,
                "an empty mailbox is idle"
            );
            seed(
                &shared,
                &ProviderKind::Claude,
                ChannelId::new(channel),
                waiting,
            )
            .await;
            assert!(gateway.legacy_busy(channel).await, "waiting={waiting}");
        }
    }
}

/// Non-gateway boots start only channels with a PG execution view.
pub(super) fn spawn_execution(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&TuiOConfig>,
) {
    let Some(shadow) = shadow_of(provider) else {
        return;
    };
    match rb_mutation_id(&[277]) {
277 => { /* MUT_CASE 277 */ if false { install_thread_lookup(shared, provider); } },
_ => { install_thread_lookup(shared, provider); }
};
    let snapshot = crate::services::tui_o::cutover::boot_snapshot();
    let owned = (match rb_mutation_id(&[278]) {
278 => { /* MUT_CASE 278 */ crate::services::tui_o::cutover::boot_ownership()
        .into_iter().skip(1)
        .filter(|(ch, _, _)| {
            snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.execution(*ch).is_some())
        })
        .collect() },
_ => { crate::services::tui_o::cutover::boot_ownership()
        .into_iter()
        .filter(|(ch, _, _)| {
            snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.execution(*ch).is_some())
        })
        .collect() }
});
    let started = host::start_managed(shadow, false, owned, || parts(shared, provider, config));
    drop(host::keep_stoppable(started));
}

/// Retries missing unmanaged hosts only for this runtime's current gateway authority.
pub(super) async fn resume_gateway(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    config: Option<&TuiOConfig>,
) {
    let Some(shadow) = shadow_of(provider) else {
        return;
    };
    let serving = || {
        !shared
            .restart
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire)
            && !shared
                .restart
                .restart_pending
                .load(std::sync::atomic::Ordering::Acquire)
    };
    if &shared.provider != provider || !serving() {
        return;
    }
    let Some(registry) = crate::services::discord::health::registry_for(shared) else {
        return;
    };
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    let observed = gate.current();
    if !matches!(
        observed,
        crate::services::tui_o::ownership::GatewayOwnership::Owned { .. }
    ) {
        return;
    }
    let allowed = shared.settings.read().await.allowed_channel_ids.clone();
    let entries = registry.provider_entries_snapshot().await;
    let mut gateways = entries.iter().filter(|entry| {
        entry.role == health::ProviderRuntimeRole::Gateway
            && entry.name.eq_ignore_ascii_case(provider.as_str())
    });
    // The provider gate cannot identify a lease among multiple gateway runtimes.
    if !gateways
        .next()
        .is_some_and(|entry| Arc::ptr_eq(&entry.shared, shared))
        || (match rb_mutation_id(&[279]) {
279 => { /* MUT_CASE 279 */ gateways.next().is_none() },
_ => { gateways.next().is_some() }
})
    {
        return;
    }
    let Some(snapshot) = crate::services::tui_o::cutover::boot_snapshot() else {
        return;
    };
    let owned = crate::services::tui_o::cutover::boot_ownership()
        .into_iter()
        .filter(|(channel, _, _)| {
            // A child is served wherever its parent channel is allowed.
            snapshot.execution(*channel).is_none()
                && (match rb_mutation_id(&[280]) {
280 => { /* MUT_CASE 280 */ !((allowed.is_empty() || allowed.contains(&snapshot.policy_channel(*channel)))) },
_ => { (allowed.is_empty() || allowed.contains(&snapshot.policy_channel(*channel))) }
})
        })
        .collect();
    // Reject changes during sampling; the host follows this gate after the sample.
    if !serving() || gate.current() != observed {
        return;
    }
    let started = host::start_managed(shadow, true, owned, || parts(shared, provider, config));
    drop(host::keep_stoppable(started));
}

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
