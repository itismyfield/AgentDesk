use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use crate::domain::ids::ChannelId;
use anyhow::{Result, anyhow, bail};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::db::agents::{
    AgentChannelBindings, load_agent_channel_bindings_pg, load_all_agent_channel_bindings_pg,
};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::agents::delegation::{self, DelegationRow};
use crate::services::channel_roles::config_projection::channel_owner;
use crate::services::cluster::node_registry::list_worker_nodes;
use crate::services::routines::store::{AutomationRow, RoutineRequester};
use crate::services::routines::{RoutineStore, builtin_check};
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, resolve_forward_target, trusted_request,
};

const NODE_LIMIT: Duration = Duration::from_secs(3);
pub const INPUTS_PATH: &str = "/api/automations/inputs";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveInputKind {
    Turn,
    QueuedInput,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LiveInput {
    pub kind: LiveInputKind,
    pub provider: String,
    pub channel_id: u64,
    pub parent_channel_id: Option<u64>,
    pub message_id: u64,
    pub user_id: Option<String>,
    pub origins: Vec<String>,
}

#[async_trait::async_trait]
pub trait LiveInputs: Send + Sync {
    async fn live_inputs(&self, only: Option<u64>) -> Result<Vec<LiveInput>, String>;
    async fn bot_owners(&self) -> Vec<u64>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Watch,
    Schedule,
    Routine,
    Delegation,
    Turn,
    QueuedInput,
}

#[derive(Clone, Debug, Serialize)]
pub struct Requester {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub id: String,
    pub kind: Kind,
    pub name: Option<String>,
    pub agent_id: Option<String>,
    pub channel_id: Option<String>,
    pub requester: Option<Requester>,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub one_shot: bool,
    pub next_check_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_stopped_until: Option<DateTime<Utc>>,
    pub allowed_actions: &'static [&'static str],
    #[serde(skip)]
    pub input: Option<(String, LiveInput)>,
    #[serde(skip)]
    pub stopped_run: bool,
}

pub fn stop_key(id: &str) -> &str {
    let input = id
        .strip_prefix("turn:")
        .or_else(|| id.strip_prefix("input:"));
    input.unwrap_or(id)
}

impl Item {
    pub fn live(&self) -> bool {
        self.allowed_actions.contains(&"stop")
    }

    pub fn requested_by(&self, user: &str) -> bool {
        let requester = self.requester.as_ref();
        requester.and_then(|r| r.user_id.as_deref()) == Some(user)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Source {
    pub node: String,
    pub status: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Viewer {
    Operator,
    User(String),
}

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub id: Option<String>,
    pub requester: Option<String>,
    pub channel_id: Option<String>,
    pub agent_id: Option<String>,
    pub kind: Option<Kind>,
    pub include_ended: bool,
}

pub struct Listing {
    pub items: Vec<Item>,
    pub sources: Vec<Source>,
}

impl Listing {
    pub fn complete(&self) -> bool {
        self.sources.iter().all(|source| source.status == "ok")
    }
}

pub struct Automations {
    pub store: RoutineStore,
    pub registry: Option<Arc<dyn LiveInputs>>,
    pub nodes: ForwardCallerContext,
    pub thread_parent: fn(u64) -> Option<u64>,
}

fn actions(live: bool) -> &'static [&'static str] {
    if live { &["stop"] } else { &[] }
}

fn routine_id(origin: &str) -> Option<&str> {
    origin.strip_prefix("routine:")?.split(':').next()
}

impl LiveInput {
    pub fn human_message_at(&self) -> Option<DateTime<Utc>> {
        self.user_id.as_ref()?;
        if self.kind != LiveInputKind::Turn
            || !crate::domain::human_input::is_real_discord_message_id_value(self.message_id)
            || !self.origins.is_empty()
        {
            return None;
        }
        Some(crate::domain::ids::MessageId::new(self.message_id).created_at())
    }
}

pub fn parent_ids(input: &LiveInput) -> Vec<String> {
    let routines = input.origins.iter().filter_map(|origin| routine_id(origin));
    let delegations = delegation::delegations_of(&input.origins);
    (routines.map(|id| format!("routine:{id}")))
        .chain(delegations.map(|origin| format!("delegation:{origin}")))
        .collect()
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

fn resolved(channel: &str) -> Option<u64> {
    crate::config::resolve_channel_alias(channel).or_else(|| channel.trim().parse().ok())
}

fn routine_item(row: AutomationRow, agents: &BTreeMap<String, AgentChannelBindings>) -> Item {
    let agent = row.agent_id.as_ref().and_then(|agent| agents.get(agent));
    let channel =
        agent.and_then(|bindings| resolved(&bindings.selected_channel(row.provider.as_deref())?));
    Item {
        id: format!("routine:{}", row.id),
        kind: match (row.wake_on_check, row.one_shot) {
            (true, _) => Kind::Watch,
            (false, true) => Kind::Schedule,
            (false, false) => Kind::Routine,
        },
        state: if row.user_stopped_until.is_some() && row.status == "enabled" {
            "user_stopped"
        } else {
            routine_state(&row)
        },
        user_stopped_until: row.user_stopped_until.filter(|_| row.status == "enabled"),
        requester: known(row.requester_user_id, row.requester_agent_id),
        target: (row.script_ref.as_deref().zip(row.check_input.as_ref()))
            .and_then(|(script, input)| builtin_check::public_target(script, input)),
        next_check_at: row.next_due_at.filter(|_| row.status == "enabled"),
        name: Some(row.name),
        agent_id: row.agent_id,
        channel_id: channel.map(|id| id.to_string()),
        parent_id: None,
        one_shot: row.one_shot,
        expires_at: row.expires_at,
        allowed_actions: if row.user_stopped_until.is_some()
            && row.stoppable
            && row.status == "enabled"
        {
            &["stop", "run_now"]
        } else {
            actions(row.stoppable)
        },
        input: None,
        stopped_run: row.run_reason.as_deref() == Some("stopped"),
    }
}

fn delegation_item(row: DelegationRow, inputs: &[(String, LiveInput)]) -> Item {
    let held = inputs.iter().find(|(_, input)| {
        delegation::delegations_of(&input.origins).any(|origin| *origin == row.origin_id)
    });
    let (state, live) = match (held.map(|(_, input)| input.kind), row.outcome.as_deref()) {
        (Some(LiveInputKind::Turn), _) => ("running", true),
        (Some(LiveInputKind::QueuedInput), _) => ("queued", true),
        (None, Some("cancelled")) => ("stopped", false),
        (None, Some(_)) => ("completed", false),
        (None, None) => ("unconfirmed", true),
    };
    Item {
        id: format!("delegation:{}", row.origin_id),
        kind: Kind::Delegation,
        name: None,
        agent_id: Some(row.worker_agent),
        channel_id: row.channel.map(|id| id.to_string()),
        requester: known(row.requester_user, row.requester_agent),
        state: if row.user_stopped_until.is_some() {
            "user_stopped"
        } else {
            state
        },
        user_stopped_until: row.user_stopped_until,
        parent_id: None,
        target: None,
        one_shot: true,
        next_check_at: (row.next_check_at_ms.filter(|_| live))
            .and_then(DateTime::from_timestamp_millis),
        expires_at: None,
        allowed_actions: if row.user_stopped_until.is_some() {
            &["restart"]
        } else {
            actions(live)
        },
        input: None,
        stopped_run: false,
    }
}

pub fn forbidden(reason: &str) -> AppError {
    AppError::new(StatusCode::FORBIDDEN, ErrorCode::Policy, reason)
}

impl Automations {
    pub fn new<R: LiveInputs + 'static>(state: &crate::app_state::AppState<R>) -> AppResult<Self> {
        let registry = state.health_registry.clone();
        Ok(Self {
            store: RoutineStore::new_with_timezone_and_checkpoint_limit(
                Arc::new(state.require_pg_pool()?.clone()),
                state.config.routines.default_timezone.clone(),
                state.config.routines.max_checkpoint_bytes,
            ),
            registry: registry.map(|registry| registry as Arc<dyn LiveInputs>),
            nodes: ForwardCallerContext::from(state),
            thread_parent: |id| {
                crate::services::channel_roles::config_projection::known_thread_parent(
                    ChannelId::new(id),
                )
            },
        })
    }

    pub async fn routine_requester(
        &self,
        agent: &str,
        channel: &str,
        require_turn: bool,
    ) -> AppResult<RoutineRequester> {
        Ok(self.routine_turn(agent, channel, require_turn).await?.0)
    }

    pub async fn routine_turn(
        &self,
        agent: &str,
        channel: &str,
        require_turn: bool,
    ) -> AppResult<(RoutineRequester, Option<LiveInput>)> {
        let bindings = load_agent_channel_bindings_pg(self.store.pool(), agent).await;
        let bindings = bindings.map_err(|error| AppError::database(error.to_string()))?;
        let owned: Vec<u64> = (bindings.iter().flat_map(AgentChannelBindings::all_channels))
            .filter_map(|channel| resolved(&channel))
            .collect();
        let failed = |error: anyhow::Error| AppError::database(error.to_string());
        let unowned = || forbidden("requester_channel_not_of_agent");
        let channel = resolved(channel)
            .filter(|id| *id != 0)
            .ok_or_else(unowned)?;
        let turn = self.channel_turn(channel).await.map_err(failed)?;
        if require_turn && turn.is_none() {
            return Err(forbidden("routine_turn_required"));
        }
        let parent = (self.thread_parent)(channel).or_else(|| turn.as_ref()?.parent_channel_id);
        let registered = [Some(channel), parent]
            .into_iter()
            .flatten()
            .find(|id| owned.contains(id))
            .ok_or_else(unowned)?;
        let user_id = self.turn_user(turn.as_ref()).await.map_err(failed)?;
        Ok((
            RoutineRequester {
                user_id,
                agent_id: Some(agent.to_string()),
                channel_id: Some(channel.to_string()),
                registered_channel: Some(registered),
            },
            turn,
        ))
    }

    pub async fn local_inputs(&self, channel: Option<u64>) -> Result<Vec<LiveInput>> {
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

    pub async fn inputs(&self) -> Result<(Vec<(String, LiveInput)>, Vec<Source>)> {
        let local = self.local_node();
        let mut reads = vec![(local.clone(), self.local_inputs(None).await)];
        if self.nodes.config.cluster.enabled {
            let ttl = self.nodes.config.cluster.lease_ttl_secs;
            let nodes = list_worker_nodes(self.store.pool(), ttl).await;
            let peers = nodes.map_err(|error| anyhow!(error))?.into_iter();
            let peers = peers.filter_map(|node| {
                let id = node["instance_id"].as_str()?.to_string();
                (id != local).then_some(id)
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
        if let Some(id) = input.origins.iter().find_map(|origin| routine_id(origin)) {
            let requester = self.store.requester(id).await?.unwrap_or_default();
            return Ok(known(requester.user_id, requester.agent_id));
        }
        let Some(origin) = delegation::delegations_of(&input.origins).next() else {
            return Ok(None);
        };
        let user = delegation::requester_user(self.store.pool(), origin).await;
        Ok(known(user.map_err(|error| anyhow!(error))?, None))
    }

    pub async fn channel_turn(&self, channel: u64) -> Result<Option<LiveInput>> {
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

    pub async fn turn_user(&self, turn: Option<&LiveInput>) -> Result<Option<String>> {
        match turn {
            Some(turn) => Ok(self.input_requester(turn).await?.and_then(|r| r.user_id)),
            None => Ok(None),
        }
    }

    pub async fn channel_user(&self, channel: u64) -> Option<String> {
        let user = async {
            self.turn_user(self.channel_turn(channel).await?.as_ref())
                .await
        };
        user.await.unwrap_or_else(|error| {
            tracing::warn!(channel, %error, "automation requester could not be derived");
            None
        })
    }

    pub async fn viewer(&self, user: String) -> Viewer {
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
            let parent = (self.thread_parent)(id);
            channel_owner(Some(&self.nodes.config), id, parent)
        });
        item.requested_by(user) || owner.is_some_and(|owner| owner.to_string() == *user)
    }

    pub async fn list(&self, viewer: &Viewer, filter: &Filter) -> Result<Listing> {
        let pool = self.store.pool();
        let (inputs, sources) = self.inputs().await?;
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
            let shown = rows.map(|row| delegation_item(row, &inputs));
            items.extend(shown.filter(|item| {
                only.is_some()
                    || filter.include_ended
                    || item.live()
                    || item.user_stopped_until.is_some()
            }));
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
            let parents = parent_ids(&input);
            if only.is_some_and(|only| {
                stop_key(&id) != stop_key(only) && !parents.iter().any(|parent| parent == only)
            }) {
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
                parent_id: parents.into_iter().next(),
                target: None,
                one_shot: false,
                next_check_at: None,
                expires_at: None,
                user_stopped_until: None,
                allowed_actions: actions(true),
                input: Some((node, input)),
                stopped_run: false,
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
