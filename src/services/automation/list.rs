use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app_state::AppState;
use crate::db::agents::{
    AgentChannelBindings, load_agent_channel_bindings_pg, load_all_agent_channel_bindings_pg,
};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::agents::delegation::{self, DelegationRow, channel_owner};
use crate::services::channel_roles::config_projection::known_thread_parent;
use crate::services::cluster::node_registry::list_worker_nodes;
use crate::services::routines::RoutineStore;
use crate::services::routines::store::{AutomationRow, RoutineRequester};
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, resolve_forward_target, trusted_request,
};

const NODE_LIMIT: Duration = Duration::from_secs(3);
const OFFLINE_NODE_HOURS: i64 = 24;
pub(crate) const INPUTS_PATH: &str = "/api/automations/inputs";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LiveInputKind {
    Turn,
    QueuedInput,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct LiveInput {
    pub(crate) kind: LiveInputKind,
    pub(crate) provider: String,
    pub(crate) channel_id: u64,
    pub(crate) message_id: u64,
    pub(crate) user_id: Option<String>,
    pub(crate) origins: Vec<String>,
}

#[async_trait::async_trait]
pub(crate) trait LiveInputs: Send + Sync {
    async fn live_inputs(&self, only: Option<u64>) -> Result<Vec<LiveInput>, String>;
    async fn bot_owners(&self) -> Vec<u64>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Watch,
    Schedule,
    Routine,
    Delegation,
    Turn,
    QueuedInput,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Requester {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) kind: Kind,
    pub(crate) name: Option<String>,
    pub(crate) agent_id: Option<String>,
    pub(crate) channel_id: Option<String>,
    pub(crate) requester: Option<Requester>,
    pub(crate) state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target: Option<String>,
    pub(crate) one_shot: bool,
    pub(crate) next_check_at: Option<DateTime<Utc>>,
    pub(crate) expires_at: Option<DateTime<Utc>>,
    pub(crate) allowed_actions: &'static [&'static str],
    #[serde(skip)]
    pub(crate) input: Option<(String, LiveInput)>,
}

impl Item {
    pub(crate) fn live(&self) -> bool {
        !self.allowed_actions.is_empty()
    }

    pub(crate) fn requested_by(&self, user: &str) -> bool {
        let requester = self.requester.as_ref();
        requester.and_then(|r| r.user_id.as_deref()) == Some(user)
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Source {
    pub(crate) node: String,
    pub(crate) status: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Viewer {
    Operator,
    User(String),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Filter {
    pub(crate) id: Option<String>,
    pub(crate) requester: Option<String>,
    pub(crate) channel_id: Option<String>,
    pub(crate) agent_id: Option<String>,
    pub(crate) kind: Option<Kind>,
    pub(crate) include_ended: bool,
}

pub(crate) struct Listing {
    pub(crate) items: Vec<Item>,
    pub(crate) sources: Vec<Source>,
}

impl Listing {
    pub(crate) fn complete(&self) -> bool {
        self.sources.iter().all(|source| source.status == "ok")
    }
}

pub(crate) struct Automations {
    pub(crate) store: RoutineStore,
    pub(crate) registry: Option<Arc<dyn LiveInputs>>,
    pub(crate) nodes: ForwardCallerContext,
}

fn actions(live: bool) -> &'static [&'static str] {
    if live { &["stop"] } else { &[] }
}

fn routine_id(origin: &str) -> Option<&str> {
    origin.strip_prefix("routine:")?.split(':').next()
}

fn parent_id(input: &LiveInput) -> Option<String> {
    let origin = input.origins.first()?;
    Some(match routine_id(origin) {
        Some(id) => format!("routine:{id}"),
        None => format!("delegation:{origin}"),
    })
}

fn known(user_id: Option<String>, agent_id: Option<String>) -> Option<Requester> {
    (user_id.is_some() || agent_id.is_some()).then_some(Requester { user_id, agent_id })
}

fn routine_state(row: &AutomationRow) -> &'static str {
    let running = row.run_status.as_deref() == Some("running");
    match (row.status.as_str(), row.pause_reason.as_deref()) {
        ("detached", _) => "stopped",
        (_, Some("completed")) => "completed",
        (_, Some("expired")) => "expired",
        ("paused", Some("decision" | "screen")) => "waiting",
        ("paused", _) => "paused",
        _ if running && row.run_action.as_deref() == Some("agent") => "queued",
        _ if running && row.wake_on_check => "checking",
        _ if running => "running",
        _ if row.run_reason.as_deref() == Some("delivery_unconfirmed") => "unconfirmed",
        _ => "waiting",
    }
}

fn watch_target(input: Option<&Value>) -> Option<String> {
    let input = input?;
    if let Some(repo) = input["repo"].as_str() {
        return Some(repo.to_string());
    }
    let url = reqwest::Url::parse(input["url"].as_str()?).ok()?;
    url.host_str().map(str::to_string)
}

fn resolved(channel: &str) -> Option<u64> {
    crate::config::resolve_channel_alias(channel).or_else(|| channel.trim().parse().ok())
}

fn routine_item(row: AutomationRow, agents: &BTreeMap<String, AgentChannelBindings>) -> Item {
    let agent = row.agent_id.as_ref().and_then(|agent| agents.get(agent));
    let channel = agent.and_then(|bindings| resolved(&bindings.primary_channel()?));
    Item {
        id: format!("routine:{}", row.id),
        kind: match (row.wake_on_check, row.one_shot) {
            (true, _) => Kind::Watch,
            (false, true) => Kind::Schedule,
            (false, false) => Kind::Routine,
        },
        state: routine_state(&row),
        requester: known(row.requester_user_id, row.requester_agent_id),
        target: watch_target(row.check_input.as_ref()),
        next_check_at: row.next_due_at.filter(|_| row.status == "enabled"),
        name: Some(row.name),
        agent_id: row.agent_id,
        channel_id: channel.map(|id| id.to_string()),
        parent_id: None,
        one_shot: row.one_shot,
        expires_at: row.expires_at,
        allowed_actions: actions(row.stoppable),
        input: None,
    }
}

fn delegation_item(row: DelegationRow, inputs: &[(String, LiveInput)], complete: bool) -> Item {
    let held = inputs
        .iter()
        .find(|(_, input)| input.origins.contains(&row.origin_id));
    let unnamed = inputs.iter().any(|(_, input)| {
        Some(input.channel_id) == row.channel && input.user_id.is_none() && input.origins.is_empty()
    });
    let (state, live) = match (held.map(|(_, input)| input.kind), row.outcome.as_deref()) {
        (Some(LiveInputKind::Turn), _) => ("running", true),
        (Some(LiveInputKind::QueuedInput), _) => ("queued", true),
        (None, Some("cancelled")) => ("stopped", false),
        (None, Some(_)) => ("completed", false),
        (None, None) => ("unconfirmed", unnamed || !complete),
    };
    Item {
        id: format!("delegation:{}", row.origin_id),
        kind: Kind::Delegation,
        name: None,
        agent_id: Some(row.worker_agent),
        channel_id: row.channel.map(|id| id.to_string()),
        requester: known(row.requester_user, row.requester_agent),
        state,
        parent_id: None,
        target: None,
        one_shot: true,
        next_check_at: (row.next_check_at_ms.filter(|_| live))
            .and_then(DateTime::from_timestamp_millis),
        expires_at: None,
        allowed_actions: actions(live),
        input: None,
    }
}

pub(crate) fn forbidden(reason: &str) -> AppError {
    AppError::new(StatusCode::FORBIDDEN, ErrorCode::Policy, reason)
}

impl Automations {
    pub(crate) fn new<R: LiveInputs + 'static>(state: &AppState<R>) -> AppResult<Self> {
        let registry = state.health_registry.clone();
        Ok(Self {
            store: RoutineStore::new_with_timezone_and_checkpoint_limit(
                Arc::new(state.require_pg_pool()?.clone()),
                state.config.routines.default_timezone.clone(),
                state.config.routines.max_checkpoint_bytes,
            ),
            registry: registry.map(|registry| registry as Arc<dyn LiveInputs>),
            nodes: ForwardCallerContext::from(state),
        })
    }

    pub(crate) async fn routine_requester(
        &self,
        agent: &str,
        channel: &str,
    ) -> AppResult<RoutineRequester> {
        let bindings = load_agent_channel_bindings_pg(self.store.pool(), agent).await;
        let bindings = bindings.map_err(|error| AppError::database(error.to_string()))?;
        let owned: Vec<u64> = (bindings.iter().flat_map(AgentChannelBindings::all_channels))
            .filter_map(|channel| resolved(&channel))
            .collect();
        let channel = resolved(channel).filter(|id| *id != 0);
        let channel = channel.filter(|id| {
            let parent = known_thread_parent(ChannelId::new(*id));
            owned.contains(id) || parent.is_some_and(|parent| owned.contains(&parent))
        });
        let channel = channel.ok_or_else(|| forbidden("requester_channel_not_of_agent"))?;
        Ok(RoutineRequester {
            user_id: self.channel_user(channel).await,
            agent_id: Some(agent.to_string()),
            channel_id: Some(channel.to_string()),
        })
    }

    pub(crate) async fn local_inputs(&self, channel: Option<u64>) -> Result<Vec<LiveInput>> {
        let registry = self.registry.as_ref();
        let registry = registry.ok_or_else(|| anyhow!("Discord runtime unavailable"))?;
        registry
            .live_inputs(channel)
            .await
            .map_err(|error| anyhow!(error))
    }

    fn local_node(&self) -> String {
        let configured = self.nodes.cluster_instance_id.clone();
        configured.unwrap_or_else(|| "local".into())
    }

    async fn node_inputs(&self, node: &str) -> Result<Vec<LiveInput>> {
        let target = resolve_forward_target(&self.nodes, Some(node), self.store.pool()).await;
        let ForwardResolution::Forward(target) = target else {
            bail!("node unavailable");
        };
        let request = trusted_request(&self.nodes, &target, reqwest::Method::GET, INPUTS_PATH);
        let request = request.map_err(|_| anyhow!("node request unavailable"))?;
        let response = request.timeout(NODE_LIMIT).send().await?;
        Ok(response.error_for_status()?.json().await?)
    }

    pub(crate) async fn inputs(&self) -> Result<(Vec<(String, LiveInput)>, Vec<Source>)> {
        let local = self.local_node();
        let mut reads = vec![(local.clone(), self.local_inputs(None).await)];
        if self.nodes.config.cluster.enabled {
            let ttl = self.nodes.config.cluster.lease_ttl_secs;
            let nodes = list_worker_nodes(self.store.pool(), ttl).await;
            let recent = Utc::now() - chrono::Duration::hours(OFFLINE_NODE_HOURS);
            let peers = nodes.map_err(|error| anyhow!(error))?.into_iter();
            let peers = peers.filter_map(|node| {
                let seen = node["last_heartbeat_at"].as_str()?;
                let seen = DateTime::parse_from_rfc3339(seen).ok()?;
                let id = node["instance_id"].as_str()?.to_string();
                (seen > recent && id != local).then_some(id)
            });
            let remote = futures::future::join_all(peers.map(|node| async move {
                let read = tokio::time::timeout(NODE_LIMIT, self.node_inputs(&node)).await;
                (
                    node,
                    read.unwrap_or_else(|_| Err(anyhow!("node timed out"))),
                )
            }));
            reads.extend(remote.await);
        }
        let (mut inputs, mut sources) = (Vec::new(), Vec::new());
        for (node, read) in reads {
            let status = match read {
                Ok(found) => {
                    inputs.extend(found.into_iter().map(|input| (node.clone(), input)));
                    "ok"
                }
                Err(error) => {
                    tracing::warn!(%node, %error, "automation inputs could not be read");
                    "unavailable"
                }
            };
            sources.push(Source { node, status });
        }
        Ok((inputs, sources))
    }

    async fn input_requester(&self, input: &LiveInput) -> Result<Option<Requester>> {
        if input.user_id.is_some() {
            return Ok(known(input.user_id.clone(), None));
        }
        let Some(origin) = input.origins.first() else {
            return Ok(None);
        };
        if let Some(id) = routine_id(origin) {
            let requester = self.store.requester(id).await?.unwrap_or_default();
            return Ok(known(requester.user_id, requester.agent_id));
        }
        let user = delegation::requester_user(self.store.pool(), origin).await;
        Ok(known(user.map_err(|error| anyhow!(error))?, None))
    }

    pub(crate) async fn channel_turn(&self, channel: u64) -> Result<Option<LiveInput>> {
        let turn =
            |input: &LiveInput| input.channel_id == channel && input.kind == LiveInputKind::Turn;
        let local = self.local_inputs(Some(channel)).await.unwrap_or_default();
        if let Some(found) = local.into_iter().find(turn) {
            return Ok(Some(found));
        }
        if !self.nodes.config.cluster.enabled {
            return Ok(None);
        }
        let (inputs, _) = self.inputs().await?;
        Ok(inputs.into_iter().map(|(_, input)| input).find(turn))
    }

    pub(crate) async fn turn_user(&self, turn: Option<&LiveInput>) -> Result<Option<String>> {
        match turn {
            Some(turn) => Ok(self.input_requester(turn).await?.and_then(|r| r.user_id)),
            None => Ok(None),
        }
    }

    pub(crate) async fn channel_user(&self, channel: u64) -> Option<String> {
        let user = async {
            self.turn_user(self.channel_turn(channel).await?.as_ref())
                .await
        };
        user.await.unwrap_or_else(|error| {
            tracing::warn!(channel, %error, "automation requester could not be derived");
            None
        })
    }

    pub(crate) async fn viewer(&self, user: String) -> Viewer {
        let owners = match &self.registry {
            Some(registry) => registry.bot_owners().await,
            None => Vec::new(),
        };
        if owners.iter().any(|owner| owner.to_string() == user) {
            Viewer::Operator
        } else {
            Viewer::User(user)
        }
    }

    fn visible(&self, viewer: &Viewer, item: &Item) -> bool {
        let Viewer::User(user) = viewer else {
            return true;
        };
        let channel = item.channel_id.as_ref().and_then(|id| id.parse().ok());
        let owner = channel.filter(|id| *id != 0).and_then(|id: u64| {
            let channel = ChannelId::new(id);
            let parent = known_thread_parent(channel).map(ChannelId::new);
            channel_owner(Some(&self.nodes.config), channel, parent)
        });
        item.requested_by(user) || owner.is_some_and(|owner| owner.to_string() == *user)
    }

    pub(crate) async fn list(&self, viewer: &Viewer, filter: &Filter) -> Result<Listing> {
        let pool = self.store.pool();
        let (inputs, sources) = self.inputs().await?;
        let complete = sources.iter().all(|source| source.status == "ok");
        let agents = load_all_agent_channel_bindings_pg(pool).await?;
        let only = filter.id.as_deref();
        let named = |prefix: &str| only.map(|id| id.strip_prefix(prefix));
        let mut items = Vec::new();
        if let None | Some(Some(_)) = named("routine:") {
            let id = named("routine:").flatten();
            let rows = self.store.automation_rows(id, filter.include_ended).await?;
            items.extend(rows.into_iter().map(|row| routine_item(row, &agents)));
        }
        if let None | Some(Some(_)) = named("delegation:") {
            let id = named("delegation:").flatten();
            let rows = delegation::delegation_rows(pool, id).await;
            let rows = rows.map_err(|error| anyhow!(error))?.into_iter();
            let shown = rows.map(|row| delegation_item(row, &inputs, complete));
            items
                .extend(shown.filter(|item| only.is_some() || filter.include_ended || item.live()));
        }
        let owners: HashMap<u64, &String> = (agents.iter())
            .flat_map(|(agent, bindings)| {
                let channels = bindings.all_channels().into_iter();
                channels.filter_map(move |channel| Some((resolved(&channel)?, agent)))
            })
            .collect();
        for (node, input) in inputs {
            let (kind, tag, state) = match input.kind {
                LiveInputKind::Turn => (Kind::Turn, "turn", "running"),
                LiveInputKind::QueuedInput => (Kind::QueuedInput, "input", "queued"),
            };
            let id = format!("{tag}:{}:{}", input.channel_id, input.message_id);
            let parent = parent_id(&input);
            if only.is_some_and(|only| id != only && parent.as_deref() != Some(only)) {
                continue;
            }
            items.push(Item {
                id,
                kind,
                name: None,
                agent_id: owners.get(&input.channel_id).map(|agent| agent.to_string()),
                channel_id: Some(input.channel_id.to_string()),
                requester: self.input_requester(&input).await?,
                state,
                parent_id: parent,
                target: None,
                one_shot: false,
                next_check_at: None,
                expires_at: None,
                allowed_actions: actions(true),
                input: Some((node, input)),
            });
        }
        items.retain(|item| {
            let is = |wanted: &Option<String>, value: &Option<String>| {
                wanted.is_none() || wanted == value
            };
            self.visible(viewer, item)
                && is(&filter.channel_id, &item.channel_id)
                && is(&filter.agent_id, &item.agent_id)
                && filter.kind.is_none_or(|kind| kind == item.kind)
                && (filter.requester.as_ref()).is_none_or(|user| item.requested_by(user))
        });
        Ok(Listing { items, sources })
    }
}
