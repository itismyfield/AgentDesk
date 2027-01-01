use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::Http;
use sqlx::PgPool;
use tokio::time::{Instant, MissedTickBehavior, timeout};

use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::{http, outbound::send_gate, status::HealthRegistry};
use crate::services::cluster::node_registry::ClusterRuntime;

const INTERVAL: Duration = Duration::from_secs(10);
const PROBE_LIMIT: Duration = Duration::from_secs(3);
const GRACE: Duration = Duration::from_secs(60);
const POST_LIMIT: Duration = Duration::from_secs(5);
const DOWN: &str = "데이터베이스에 1분 넘게 연결하지 못했어요. 연결 상태를 확인해 주세요.";
const BACK: &str = "데이터베이스에 다시 연결됐어요.";

pub(super) struct Watch<T> {
    target: Option<T>,
    failed_since: Option<Instant>,
    attempted: bool,
    announced: bool,
}

impl<T> Default for Watch<T> {
    fn default() -> Self {
        Self {
            target: None,
            failed_since: None,
            attempted: false,
            announced: false,
        }
    }
}

impl<T> Watch<T> {
    pub(super) fn healthy(&mut self, target: Option<T>) -> Option<T> {
        let last = std::mem::replace(&mut self.target, target);
        self.failed_since = None;
        self.attempted = false;
        std::mem::take(&mut self.announced)
            .then_some(last)
            .flatten()
    }

    pub(super) fn failed(&mut self, now: Instant) -> Option<&T> {
        if now.duration_since(*self.failed_since.get_or_insert(now)) <= GRACE || self.attempted {
            return None;
        }
        self.attempted = true;
        self.target.as_ref()
    }

    pub(super) fn sent(&mut self, confirmed: bool) {
        self.announced = confirmed;
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Route {
    workspace: String,
    agent: String,
    enabled_at: i64,
}

impl Route {
    fn active() -> Option<Self> {
        let config = crate::config::snapshot()?;
        let (workspace, settings) = crate::config::workspaces::ops(&config.workspaces)?;
        Some(Self {
            workspace: workspace.clone(),
            agent: settings.decision_agent.clone(),
            enabled_at: crate::config_live_reload::ops_alerts_since()?.0,
        })
    }
}

#[derive(Clone)]
struct Destination {
    route: Route,
    epoch: u64,
    http: Arc<Http>,
    channel: ChannelId,
}

impl Destination {
    async fn lookup(
        pool: &PgPool,
        registry: &HealthRegistry,
        route: &Route,
        epoch: u64,
    ) -> Result<Option<Self>, ()> {
        use crate::services::routines::provider_choice::ProviderRouteError;
        let (provider, channel) =
            match crate::services::project_engine::agent::parent_of(pool, &route.agent, None).await
            {
                Ok(pair) => pair,
                Err(e)
                    if matches!(
                        e.downcast_ref::<ProviderRouteError>(),
                        Some(ProviderRouteError::Database(_))
                    ) =>
                {
                    return Err(());
                }
                Err(_) => return Ok(None),
            };
        let channel = ChannelId::new(channel);
        let Some(provider) = ProviderKind::from_str(&provider) else {
            return Ok(None);
        };
        Ok(send_gate::provider_http(registry, &provider, channel)
            .await
            .ok()
            .map(|http| Self {
                route: route.clone(),
                epoch,
                http,
                channel,
            }))
    }

    async fn post(&self, notice: &str) -> bool {
        use crate::domain::outbound::alert_origin::prepend_operational_alert_origin;
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let body = serde_json::json!({
            "content": prepend_operational_alert_origin(notice),
            "allowed_mentions":{"parse":[]}, "nonce": &nonce[..24], "enforce_nonce":true,
        });
        for attempt in 0..3 {
            if Route::active().as_ref() != Some(&self.route) {
                return false;
            }
            match timeout(
                POST_LIMIT,
                http::dispatch_channel_card_once(&self.http, self.channel, &body),
            )
            .await
            {
                Ok(Ok(_)) => return true,
                Ok(Err(error)) => {
                    let error = http::classify_discord_post_error(error);
                    if !error.unsent() || !error.is_transient() || attempt == 2 {
                        return false;
                    }
                }
                Err(_) => return false,
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    }
}

pub(super) async fn run(pool: &PgPool, registry: &HealthRegistry, cluster: &ClusterRuntime) {
    let probe = pool
        .options()
        .clone()
        .min_connections(0)
        .max_connections(1)
        .acquire_timeout(PROBE_LIMIT)
        .idle_timeout(Some(Duration::from_secs(60)))
        .connect_lazy_with(
            (*pool.connect_options())
                .clone()
                .application_name("agentdesk-db-health"),
        );
    let mut watch: Watch<Destination> = Watch::default();
    let mut ticks = tokio::time::interval(INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let Some(route) = Route::active() else {
            let _ = watch.healthy(None);
            continue;
        };
        if !matches!(
            timeout(PROBE_LIMIT, sqlx::query("SELECT 1").execute(&probe)).await,
            Ok(Ok(_))
        ) {
            if let Some(last) = watch.failed(Instant::now()) {
                let confirmed = last.post(DOWN).await;
                watch.sent(confirmed);
            }
            continue;
        }
        let destination = if let Some(epoch) = cluster.leader_epoch() {
            match timeout(
                PROBE_LIMIT,
                Destination::lookup(&probe, registry, &route, epoch),
            )
            .await
            {
                Ok(Ok(target)) => target,
                _ => watch
                    .target
                    .as_ref()
                    .filter(|target| target.epoch == epoch && target.route == route)
                    .cloned(),
            }
        } else {
            None
        };
        if let Some(last) = watch.healthy(destination) {
            last.post(BACK).await;
        }
    }
}
