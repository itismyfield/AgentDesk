use std::time::Duration;

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use serde::Serialize;

use super::list::{
    Automations, Filter, Item, Kind, Listing, LiveInput, Viewer, parent_ids, stop_key,
};
use crate::services::agents::delegation;
use crate::services::routines::store::RoutineStop;

const ROUNDS: usize = 3;
const SETTLE: Duration = Duration::from_secs(1);
const END_UNRECORDED: &str = "delegation_execution_unconfirmed";

pub async fn user_stopped(
    pool: &sqlx::PgPool,
    user: impl std::fmt::Display,
    origins: &[String],
) -> Result<()> {
    if let Some(origin) = origins.iter().find(|s| s.starts_with("routine:")) {
        let config = crate::config::snapshot();
        let timezone = config
            .as_ref()
            .map(|c| c.routines.default_timezone.as_str())
            .unwrap_or("UTC");
        crate::services::routines::RoutineStore::stopped_input(pool, timezone, origin, user)
            .await?;
    } else if let Some(origin) = delegation::delegations_of(origins).next() {
        delegation::user_stop::stop(pool, origin, user).await?;
    }
    Ok(())
}

pub enum Scope {
    Item(String),
    Requester(String),
}

pub type Stopped = (&'static str, Option<DateTime<Utc>>);

#[async_trait::async_trait]
pub trait InputStop: Sync {
    async fn stop(&self, node: &str, input: &LiveInput) -> Result<Stopped, String>;
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub id: String,
    pub result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_stopped_until: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct Outcomes(Vec<Outcome>);

impl Outcomes {
    fn find(&mut self, id: &str) -> Option<&mut Outcome> {
        let mut known = self.0.iter_mut();
        known.find(|outcome| stop_key(&outcome.id) == stop_key(id))
    }

    fn set(&mut self, id: &str, result: &'static str, reason: Option<String>) {
        match self.find(id) {
            Some(outcome) => (outcome.result, outcome.reason) = (result, reason),
            None => self.0.push(Outcome {
                id: id.to_string(),
                result,
                reason,
                user_stopped_until: None,
            }),
        }
    }
}

impl Automations {
    async fn targets(&self, scope: &Scope, viewer: &Viewer, ended: bool) -> Result<Listing> {
        let mut filter = Filter {
            include_ended: ended,
            ..Default::default()
        };
        match scope {
            Scope::Item(id) => filter.id = Some(id.clone()),
            Scope::Requester(user) => filter.requester = Some(user.clone()),
        }
        self.list(viewer, &filter).await
    }

    pub async fn stop(
        &self,
        scope: Scope,
        viewer: &Viewer,
        caller: Option<&LiveInput>,
        control: &dyn InputStop,
    ) -> Result<Option<Vec<Outcome>>> {
        let caller = caller.map(|turn| format!("turn:{}:{}", turn.channel_id, turn.message_id));
        let mut outcomes = Outcomes::default();
        let mut listing = self.targets(&scope, viewer, true).await?;
        if let Scope::Item(id) = &scope {
            if listing.items.is_empty() {
                return Ok(None);
            }
            if (listing.items.iter()).any(|item| stop_key(&item.id) == stop_key(id)) {
                outcomes.set(id, "already_ended", None);
            }
        }
        for _ in 0..ROUNDS {
            let kept = kept_by_caller(&listing.items, caller.as_deref());
            if self.close(&listing, &kept, &mut outcomes).await? {
                listing = self.targets(&scope, viewer, false).await?;
            }
            listing.items.retain(Item::live);
            let kept = kept_by_caller(&listing.items, caller.as_deref());
            listing.items.sort_by_key(|item| item.kind == Kind::Turn);
            for item in listing.items.iter().filter(|item| !kept.contains(&item.id)) {
                if let Some((node, input)) = &item.input {
                    match control.stop(node, input).await {
                        Ok((result, until)) => {
                            outcomes.set(&item.id, result, None);
                            for parent in parent_ids(input) {
                                let parent = parent.starts_with("delegation:").then_some(parent);
                                if let Some(own) = parent.and_then(|id| outcomes.find(&id)) {
                                    (own.result, own.reason) = (result, None);
                                    own.user_stopped_until = until.or(own.user_stopped_until);
                                }
                            }
                        }
                        Err(reason) => {
                            let known = outcomes.find(&item.id);
                            if known.is_none_or(|own| own.result != "stopped") {
                                outcomes.set(&item.id, "failed", Some(reason));
                            }
                        }
                    }
                }
            }
            if listing.items.iter().any(|item| !kept.contains(&item.id)) {
                tokio::time::sleep(SETTLE).await;
            }
            listing = self.targets(&scope, viewer, false).await?;
            listing.items.retain(Item::live);
            let kept = kept_by_caller(&listing.items, caller.as_deref());
            if listing.items.iter().all(|item| kept.contains(&item.id)) {
                break;
            }
        }
        let kept = kept_by_caller(&listing.items, caller.as_deref());
        for item in &listing.items {
            if kept.contains(&item.id) {
                outcomes.set(&item.id, "caller_turn", None);
            } else if (outcomes.find(&item.id)).is_none_or(|own| own.result != "failed") {
                let reason = match item.state {
                    "unconfirmed" => END_UNRECORDED,
                    _ => "still_running",
                };
                outcomes.set(&item.id, "unconfirmed", Some(reason.into()));
            }
        }
        for source in listing.sources.iter().filter(|s| s.status != "ok") {
            let id = format!("node:{}", source.node);
            outcomes.set(&id, "unconfirmed", Some("node_unreachable".into()));
        }
        Ok(Some(outcomes.0))
    }

    async fn close(
        &self,
        listing: &Listing,
        kept: &[String],
        outcomes: &mut Outcomes,
    ) -> Result<bool> {
        let mut closed = false;
        for item in listing.items.iter().filter(|item| !kept.contains(&item.id)) {
            if let Some(origin) = item.id.strip_prefix("delegation:")
                && item.next_check_at.is_some()
            {
                let forgotten = delegation::forget_next_check(self.store.pool(), origin).await;
                forgotten.map_err(|error| anyhow!(error))?;
                outcomes.set(&item.id, "unconfirmed", Some(END_UNRECORDED.into()));
            }
            let Some(id) = item.id.strip_prefix("routine:") else {
                continue;
            };
            if !item.live() && !item.stopped_run {
                continue;
            }
            closed = true;
            match self.store.stop_routine(id).await? {
                RoutineStop::Stopped => outcomes.set(&item.id, "stopped", None),
                RoutineStop::AlreadyEnded if !item.live() => {}
                RoutineStop::AlreadyEnded => outcomes.set(&item.id, "already_ended", None),
                RoutineStop::AdmissionUnsettled => {
                    let reason = Some("input_admission_in_progress".into());
                    outcomes.set(&item.id, "unconfirmed", reason);
                }
            }
        }
        Ok(closed)
    }
}

fn kept_by_caller(items: &[Item], caller: Option<&str>) -> Vec<String> {
    let turn = items.iter().find(|item| Some(item.id.as_str()) == caller);
    let parent = turn.and_then(|item| item.parent_id.clone());
    let parent = parent.filter(|id| id.starts_with("delegation:"));
    turn.map(|item| item.id.clone())
        .into_iter()
        .chain(parent)
        .collect()
}
