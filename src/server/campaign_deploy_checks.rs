use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use reqwest::{RequestBuilder, StatusCode};
use serde_json::Value;
use sqlx::PgPool;

use crate::db::campaigns::{
    self, Campaign, CampaignError,
    deploy_checks::{
        self, CheckReceipt, HostEvidence, Observation, Probe, Rollout, Seen, Targets, Verdict,
    },
};
use crate::services::{
    cluster::node_registry,
    session_forwarding::{ForwardCallerContext, probe::build_witness},
};

const GITHUB_REPO: &str = "https://api.github.com/repos/itismyfield/AgentDesk";
const HTTP_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;

#[async_trait]
pub(super) trait Evidence: Send + Sync {
    async fn live(&self, rollout: &Rollout) -> Option<Live>;

    async fn ancestor(&self, merge: &str, release: &str) -> bool;

    async fn main_ci(&self, release: &str) -> Option<CheckReceipt>;
}

pub(super) struct Live {
    pub hosts: BTreeMap<String, HostEvidence>,
    pub health: Option<Verdict>,
    pub relay_hosts: BTreeSet<String>,
}

pub(super) fn targets(config: &crate::config::Config, instance: Option<&str>) -> Targets {
    if config
        .server
        .auth_token
        .as_deref()
        .is_none_or(|token| token.trim().is_empty())
    {
        return Targets::default();
    }
    Targets {
        local: instance.map(str::to_owned),
        configured: config
            .cluster
            .nodes
            .iter()
            .filter(|(id, node)| {
                id.as_str() != "cluster"
                    && node.trusted_forward_origin.is_some()
                    && campaigns::validate_id(id).is_ok()
            })
            .map(|(id, _)| id.clone())
            .collect(),
    }
}

pub(super) struct Ports {
    context: ForwardCallerContext,
    http: reqwest::Client,
}

impl Ports {
    pub fn new(
        pool: &PgPool,
        config: Arc<crate::config::Config>,
        instance: Option<String>,
    ) -> Option<Self> {
        config
            .server
            .auth_token
            .as_deref()
            .filter(|token| !token.trim().is_empty())?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(HTTP_TIMEOUT)
            .user_agent("AgentDesk-Campaign-Deploy-Check")
            .build()
            .ok()?;
        Some(Self {
            context: ForwardCallerContext {
                pg_pool: Some(pool.clone()),
                config,
                cluster_instance_id: instance,
            },
            http,
        })
    }

    async fn local_detail(&self) -> Option<Value> {
        let token = self.context.config.server.auth_token.as_deref()?;
        let port = self.context.config.server.port;
        fetch_json(
            self.http
                .get(format!("http://127.0.0.1:{port}/api/health/detail"))
                .bearer_auth(token),
            true,
        )
        .await
    }
}

async fn fetch_json(request: RequestBuilder, allow_unhealthy: bool) -> Option<Value> {
    let mut response = request.send().await.ok()?;
    if response.status() != StatusCode::OK
        && !(allow_unhealthy && response.status() == StatusCode::SERVICE_UNAVAILABLE)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_REPLY_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

fn check_host(
    expected_boot: &str,
    expected_hostname: &str,
    instance: &str,
    health: &Value,
    rollout: &Rollout,
    declared: &deploy_checks::HostRollout,
    queried: DateTime<Utc>,
) -> Option<HostEvidence> {
    let boot = health["boot_incarnation"].as_str()?;
    let identity = health.pointer("/release_source/node_hostname")?.as_str()?;
    let binary = health.get("running_binary")?;
    let boot_started_at_ms = binary["boot_started_at_ms"].as_i64()?;
    let reported: DateTime<Utc> = binary["observed_at"].as_str()?.parse().ok()?;
    if boot != declared.boot
        || boot == declared.previous_boot
        || expected_boot != boot
        || identity != expected_hostname
        || binary["instance_id"].as_str()? != instance
        || binary["source_sha"].as_str()? != rollout.release_sha
        || binary["binary_digest"].as_str()? != declared.binary_digest
        || boot_started_at_ms <= rollout.started_at.timestamp_millis()
        || boot_started_at_ms > reported.timestamp_millis()
        || reported < queried - chrono::Duration::seconds(2)
        || reported > Utc::now() + chrono::Duration::seconds(2)
    {
        return None;
    }
    Some(HostEvidence {
        boot: boot.to_owned(),
        boot_started_at_ms,
        binary_digest: declared.binary_digest.clone(),
    })
}

#[async_trait]
impl Evidence for Ports {
    async fn live(&self, rollout: &Rollout) -> Option<Live> {
        let pool = self.context.pg_pool.as_ref()?;
        let nodes =
            node_registry::list_worker_nodes(pool, self.context.config.cluster.lease_ttl_secs)
                .await
                .ok()?;
        let all =
            futures::future::join_all(rollout.hosts.iter().map(|(instance, declared)| async {
                let queried = Utc::now();
                let witness =
                    if self.context.cluster_instance_id.as_deref() == Some(instance.as_str()) {
                        let health = self.local_detail().await?;
                        let boot = crate::services::process_boot::initialize();
                        let hostname = crate::services::platform::hostname_short();
                        let witness = check_host(
                            &boot.id, &hostname, instance, &health, rollout, declared, queried,
                        )?;
                        (witness, health)
                    } else {
                        let node = nodes.iter().find(|node| {
                            node["instance_id"].as_str() == Some(instance.as_str())
                                && node["status"] == "online"
                        })?;
                        let boot = node
                            .pointer("/capabilities/execution_readiness/boot_id")?
                            .as_str()?;
                        let hostname = node["hostname"].as_str()?;
                        let health = build_witness::deployment_detail(&self.context, node)
                            .await
                            .ok()?;
                        let witness = check_host(
                            boot, hostname, instance, &health, rollout, declared, queried,
                        )?;
                        (witness, health)
                    };
                let (witness, health) = witness;
                let healthy = match health["status"].as_str() {
                    Some("healthy") => Some(Verdict::Passed),
                    Some("unhealthy") => Some(Verdict::Failed),
                    _ => None,
                };
                let relay = health["cluster_standby"] != true
                    && health.pointer("/modules/gateway").and_then(Value::as_bool) != Some(false);
                Some((instance.clone(), witness, healthy, relay))
            }))
            .await;
        let mut hosts = BTreeMap::new();
        let mut health = Some(Verdict::Passed);
        let mut relay_hosts = BTreeSet::new();
        for item in all {
            let (id, witness, observed_health, relay) = item?;
            health = match (health, observed_health) {
                (Some(Verdict::Failed), _) | (_, Some(Verdict::Failed)) => Some(Verdict::Failed),
                (Some(Verdict::Passed), Some(Verdict::Passed)) => Some(Verdict::Passed),
                _ => None,
            };
            if relay {
                relay_hosts.insert(id.clone());
            }
            hosts.insert(id, witness);
        }
        Some(Live {
            hosts,
            health,
            relay_hosts,
        })
    }

    async fn ancestor(&self, merge: &str, release: &str) -> bool {
        if !deploy_checks::lower_hex(merge, 40) || !deploy_checks::lower_hex(release, 40) {
            return false;
        }
        if merge == release {
            return true;
        }
        let reply = fetch_json(
            self.http
                .get(format!("{GITHUB_REPO}/compare/{merge}...{release}")),
            false,
        )
        .await;
        reply.is_some_and(|body| {
            body.pointer("/merge_base_commit/sha")
                .and_then(Value::as_str)
                == Some(merge)
                && body["status"] == "ahead"
        })
    }

    async fn main_ci(&self, release: &str) -> Option<CheckReceipt> {
        if !deploy_checks::lower_hex(release, 40) {
            return None;
        }
        let body = fetch_json(
            self.http
                .get(format!("{GITHUB_REPO}/actions/workflows/ci-main.yml/runs"))
                .query(&[
                    ("head_sha", release),
                    ("branch", "main"),
                    ("per_page", "10"),
                ]),
            false,
        )
        .await?;
        let runs = body["workflow_runs"].as_array()?;
        let run = runs
            .iter()
            .filter(|run| run["head_sha"] == release && run["head_branch"] == "main")
            .filter(|run| {
                run["path"].as_str().is_some_and(|path| {
                    path.split('@').next() == Some(".github/workflows/ci-main.yml")
                })
            })
            .max_by_key(|run| (run["id"].as_i64(), run["run_attempt"].as_i64()))?;
        let verdict = match (run["status"].as_str()?, run["conclusion"].as_str()?) {
            ("completed", "success") => Verdict::Passed,
            ("completed", "failure") => Verdict::Failed,
            _ => return None,
        };
        Some(CheckReceipt {
            verdict,
            evidence_ref: format!(
                "ci-main:{}/{}",
                run["id"].as_u64()?,
                run["run_attempt"].as_u64()?
            ),
        })
    }
}

pub(super) async fn receive(
    pool: &PgPool,
    id: &str,
    rollout: Rollout,
    ports: &impl Evidence,
) -> Result<Seen, CampaignError> {
    let now = Utc::now();
    rollout.validate(now)?;
    let campaign = campaigns::get(pool, id).await?;
    if let Some(seen) = deploy_checks::duplicate(&campaign, &rollout)? {
        return Ok(seen);
    }
    let candidates = deploy_checks::candidates(&campaign, &rollout, now);
    if candidates.is_empty() || candidates.len() > deploy_checks::MAX_TARGETS {
        return Err(CampaignError::Conflict);
    }
    let proven = futures::future::join_all(candidates.iter().map(|merge| async {
        let valid = ports.ancestor(merge, &rollout.release_sha).await;
        valid.then(|| merge.clone())
    }))
    .await
    .into_iter()
    .flatten()
    .collect::<BTreeSet<_>>();
    if proven.is_empty() {
        return Err(CampaignError::Conflict);
    }
    let live = ports
        .live(&rollout)
        .await
        .filter(|live| Observation::matches_hosts(&rollout, &live.hosts))
        .ok_or(CampaignError::Conflict)?;
    let verified_at = Utc::now();
    deploy_checks::observe(
        pool,
        id,
        campaign.revision,
        Observation {
            rollout,
            verified_at,
            hosts: live.hosts,
        },
        &proven,
        verified_at,
    )
    .await
}

pub(super) async fn human_result(
    pool: &PgPool,
    id: &str,
    result: deploy_checks::HumanResult,
    ports: &impl Evidence,
) -> Result<Seen, CampaignError> {
    let campaign = campaigns::get(pool, id).await?;
    let check = campaign
        .nodes
        .iter()
        .find(|node| node.input.id == result.node_id)
        .ok_or(CampaignError::NotFound)?
        .deploy_verification
        .as_ref()
        .filter(|check| check.attempt_id == result.attempt_id)
        .ok_or(CampaignError::Conflict)?;
    let observed = check.observation.as_ref().ok_or(CampaignError::Conflict)?;
    let live = ports
        .live(&observed.rollout)
        .await
        .ok_or(CampaignError::Conflict)?;
    if live.hosts != observed.hosts {
        return Err(CampaignError::Conflict);
    }
    deploy_checks::settle_human(pool, id, &result, observed, Utc::now()).await
}

fn recorded_probe(rollout: &Rollout, live: &Live, probe: Probe) -> Option<CheckReceipt> {
    let count = if probe == Probe::RelayRoundTrip {
        if live.relay_hosts.len() != 1 {
            return None;
        }
        live.relay_hosts.len()
    } else {
        rollout.hosts.len()
    };
    let receipts: Vec<_> = rollout
        .hosts
        .iter()
        .filter(|(id, _)| probe != Probe::RelayRoundTrip || live.relay_hosts.contains(*id))
        .filter_map(|(_, host)| host.checks.get(&probe))
        .collect();
    let verdict = if receipts
        .iter()
        .any(|check| check.verdict == Verdict::Failed)
    {
        Verdict::Failed
    } else if receipts.len() == count {
        Verdict::Passed
    } else {
        return None;
    };
    Some(CheckReceipt {
        verdict,
        evidence_ref: format!("rollout:{}", rollout.rollout_id),
    })
}

pub(super) async fn tick_one(
    pool: &PgPool,
    id: &str,
    ports: &impl Evidence,
) -> Result<Option<Campaign>, CampaignError> {
    let Some(work) = deploy_checks::claim(pool, id, Utc::now()).await? else {
        return Ok(None);
    };
    let observed = &work.observation;
    let mut results = BTreeMap::new();
    let main_ci = if work.probes.contains(&Probe::MainCi) {
        ports.main_ci(&observed.rollout.release_sha).await
    } else {
        None
    };
    if let Some(live) = ports
        .live(&observed.rollout)
        .await
        .filter(|live| live.hosts == observed.hosts)
    {
        for probe in &work.probes {
            let receipt = match probe {
                Probe::MainCi => main_ci.clone(),
                Probe::HealthDetail => live.health.map(|verdict| CheckReceipt {
                    verdict,
                    evidence_ref: format!("rollout:{}", observed.rollout.rollout_id),
                }),
                Probe::Human => None,
                Probe::FailClosedWarnRate | Probe::RelayRoundTrip => {
                    recorded_probe(&observed.rollout, &live, *probe)
                }
            };
            if let Some(receipt) = receipt {
                results.insert(*probe, receipt);
            }
        }
    }
    deploy_checks::settle(pool, &work, results, Utc::now()).await
}

pub(super) async fn tick(
    pool: &PgPool,
    config: Arc<crate::config::Config>,
    instance: Option<String>,
) -> Result<(), CampaignError> {
    let ports = Ports::new(pool, config, instance);
    let campaigns = deploy_checks::due_campaigns(pool, Utc::now()).await?;
    futures::stream::iter(campaigns)
        .for_each_concurrent(4, |id| {
            let ports = ports.as_ref();
            async move {
                let result = if let Some(ports) = ports {
                    tick_one(pool, &id, ports).await.map(drop)
                } else {
                    deploy_checks::expire(pool, &id, Utc::now()).await
                };
                match result {
                    Ok(()) | Err(CampaignError::Conflict) => {}
                    Err(error) => tracing::warn!(campaign = id, %error, "deploy-check tick failed"),
                }
            }
        })
        .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use serde_json::json;

    #[test]
    fn current_boot_sha_and_digest_are_required_for_deploy_evidence() {
        let now = Utc::now();
        let declared = deploy_checks::HostRollout {
            previous_boot: "previous".into(),
            boot: "current".into(),
            binary_digest: "a".repeat(64),
            checks: BTreeMap::new(),
        };
        let rollout = Rollout {
            rollout_id: uuid::Uuid::nil(),
            release_sha: "b".repeat(40),
            deploy_target: "front".into(),
            started_at: now - Duration::seconds(1),
            hosts: BTreeMap::from([("front".into(), declared.clone())]),
        };
        let health = json!({
            "boot_incarnation": "current",
            "release_source": {"node_hostname": "host"},
            "running_binary": {
                "instance_id": "front",
                "source_sha": rollout.release_sha,
                "binary_digest": declared.binary_digest,
                "boot_started_at_ms": now.timestamp_millis(),
                "observed_at": now,
            }
        });
        let witness =
            |body: &Value| check_host("current", "host", "front", body, &rollout, &declared, now);
        assert!(witness(&health).is_some());
        for (path, wrong) in [
            ("/boot_incarnation", json!("previous")),
            ("/release_source/node_hostname", json!("other-host")),
            ("/running_binary/instance_id", json!("peer")),
            ("/running_binary/source_sha", json!("c".repeat(40))),
            ("/running_binary/binary_digest", json!("d".repeat(64))),
            (
                "/running_binary/boot_started_at_ms",
                json!(rollout.started_at.timestamp_millis()),
            ),
            (
                "/running_binary/observed_at",
                json!(now - Duration::seconds(3)),
            ),
        ] {
            let mut body = health.clone();
            *body.pointer_mut(path).unwrap() = wrong;
            assert!(witness(&body).is_none(), "{path}");
        }
        assert!(
            check_host(
                "previous", "host", "front", &health, &rollout, &declared, now
            )
            .is_none()
        );
    }
}
