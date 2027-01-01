use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::Http;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection, PgPool};
use tokio::time::{Instant, MissedTickBehavior, timeout};

use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::{http, outbound::send_gate, runtime_store, status::HealthRegistry};
use crate::services::cluster::node_registry::ClusterRuntime;

const INTERVAL: Duration = Duration::from_secs(10);
const PROBE_LIMIT: Duration = Duration::from_secs(3);
const GRACE: Duration = Duration::from_secs(60);
const POST_LIMIT: Duration = Duration::from_secs(5);
const DOWN: &str = "데이터베이스에 1분 넘게 연결하지 못했어요. 연결 상태를 확인해 주세요.";
const BACK: &str = "데이터베이스에 다시 연결됐어요.";

#[derive(Default)]
struct Watch {
    target: Option<Destination>,
    failed_since: Option<Instant>,
    attempted: bool,
}

impl Watch {
    fn healthy(&mut self, target: Option<Destination>) {
        *self = Self {
            target,
            ..Self::default()
        };
    }

    fn failed(&mut self, now: Instant) -> Option<&Destination> {
        if now.duration_since(*self.failed_since.get_or_insert(now)) <= GRACE || self.attempted {
            return None;
        }
        self.attempted = true;
        self.target.as_ref()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Route {
    workspace: String,
    agent: String,
    #[serde(skip)]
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

#[derive(PartialEq, Eq)]
enum Delivery {
    Possible,
    Retry,
    Refused,
}

#[derive(Serialize, Deserialize)]
struct Announced {
    route: Route,
    provider: String,
    channel: ChannelId,
}

impl Announced {
    fn path() -> Option<PathBuf> {
        runtime_store::runtime_root().map(|root| root.join("database_outage.json"))
    }

    fn load() -> Option<Self> {
        serde_json::from_slice(&std::fs::read(Self::path()?).ok()?).ok()
    }

    fn save(&self) {
        let saved = Self::path()
            .ok_or_else(|| "runtime root unavailable".to_owned())
            .and_then(|path| {
                let data = serde_json::to_string(self).map_err(|error| error.to_string())?;
                runtime_store::atomic_write(&path, &data)
            });
        if let Err(error) = saved {
            tracing::warn!(%error, "database outage notice was not recorded");
        }
    }

    fn forget() {
        if let Some(path) = Self::path()
            && let Err(error) = crate::runtime_layout::remove_file_if_present(&path)
        {
            tracing::warn!(%error, "database outage record was not removed");
        }
    }

    async fn recovered(&self, registry: &HealthRegistry, route: &Route) -> Delivery {
        if (&self.route.workspace, &self.route.agent) != (&route.workspace, &route.agent) {
            return Delivery::Refused;
        }
        let Some(provider) = ProviderKind::from_str(&self.provider) else {
            return Delivery::Refused;
        };
        let Ok(http) = send_gate::provider_http(registry, &provider, self.channel).await else {
            return Delivery::Retry;
        };
        let target = Destination {
            route: route.clone(),
            epoch: 0,
            provider,
            http,
            channel: self.channel,
        };
        target.post(BACK).await
    }
}

struct Destination {
    route: Route,
    epoch: u64,
    provider: ProviderKind,
    http: Arc<Http>,
    channel: ChannelId,
}

impl Destination {
    async fn lookup(
        db: &mut PgConnection,
        registry: &HealthRegistry,
        route: &Route,
        epoch: u64,
    ) -> Result<Option<Self>, ()> {
        use crate::services::routines::provider_choice::ProviderRouteError;
        let (provider, channel) =
            match crate::services::project_engine::agent::parent_of(db, &route.agent, None).await {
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
                provider,
                http,
                channel,
            }))
    }

    async fn post(&self, notice: &str) -> Delivery {
        use crate::domain::outbound::alert_origin::prepend_operational_alert_origin;
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let body = serde_json::json!({
            "content": prepend_operational_alert_origin(notice),
            "allowed_mentions":{"parse":[]}, "nonce": &nonce[..24], "enforce_nonce":true,
        });
        for _ in 0..3 {
            if Route::active().as_ref() != Some(&self.route) {
                return Delivery::Refused;
            }
            match timeout(
                POST_LIMIT,
                http::dispatch_channel_card_once(&self.http, self.channel, &body),
            )
            .await
            {
                Ok(Ok(())) | Err(_) => return Delivery::Possible,
                Ok(Err(error)) => {
                    let error = http::classify_discord_post_error(error);
                    if !error.unsent() {
                        return Delivery::Possible;
                    }
                    if !error.is_transient() {
                        return Delivery::Refused;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Delivery::Retry
    }
}

async fn connect(options: &PgConnectOptions) -> Option<PgConnection> {
    timeout(PROBE_LIMIT, async {
        let mut db = PgConnection::connect_with(options).await?;
        sqlx::query("SELECT 1").execute(&mut db).await?;
        Ok::<_, sqlx::Error>(db)
    })
    .await
    .ok()?
    .ok()
}

pub(super) async fn run(pool: &PgPool, registry: &HealthRegistry, cluster: &ClusterRuntime) {
    let options = (*pool.connect_options())
        .clone()
        .application_name("agentdesk-db-health");
    let mut watch = Watch::default();
    let mut announced = Announced::load();
    let mut ticks = tokio::time::interval(INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let Some(route) = Route::active() else {
            watch.healthy(None);
            if crate::config::snapshot().is_some() && announced.take().is_some() {
                Announced::forget();
            }
            continue;
        };
        let Some(mut db) = connect(&options).await else {
            if let Some(last) = watch.failed(Instant::now())
                && last.post(DOWN).await == Delivery::Possible
            {
                let notice = Announced {
                    route: last.route.clone(),
                    provider: last.provider.as_str().to_owned(),
                    channel: last.channel,
                };
                notice.save();
                announced = Some(notice);
            }
            continue;
        };
        let destination = if let Some(epoch) = cluster.leader_epoch() {
            match timeout(
                PROBE_LIMIT,
                Destination::lookup(&mut db, registry, &route, epoch),
            )
            .await
            {
                Ok(Ok(target)) => target,
                _ => watch
                    .target
                    .take()
                    .filter(|target| target.epoch == epoch && target.route == route),
            }
        } else {
            None
        };
        let _ = timeout(PROBE_LIMIT, db.close()).await;
        watch.healthy(destination);
        if let Some(notice) = &announced
            && notice.recovered(registry, &route).await != Delivery::Retry
        {
            announced = None;
            Announced::forget();
        }
    }
}
