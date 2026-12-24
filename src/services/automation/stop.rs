use std::time::Duration;

use anyhow::Result;
use serde::Serialize;

use super::list::{Automations, Filter, Item, Kind, Listing, LiveInput, Viewer};
use crate::services::routines::store::RoutineStop;

const ROUNDS: usize = 3;
const SETTLE: Duration = Duration::from_secs(1);

pub(crate) enum Scope {
    Item(String),
    Requester(String),
}

#[async_trait::async_trait]
pub(crate) trait InputStop: Sync {
    async fn stop(&self, node: &str, input: &LiveInput) -> Result<&'static str, String>;
}

#[derive(Debug, Serialize)]
pub(crate) struct Outcome {
    pub(crate) id: String,
    pub(crate) result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

#[derive(Default)]
struct Outcomes(Vec<Outcome>);

impl Outcomes {
    fn set(&mut self, id: &str, result: &'static str, reason: Option<String>) {
        match self.0.iter_mut().find(|outcome| outcome.id == id) {
            Some(outcome) => (outcome.result, outcome.reason) = (result, reason),
            None => self.0.push(Outcome {
                id: id.to_string(),
                result,
                reason,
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

    pub(crate) async fn stop(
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
            if listing.items.iter().any(|item| item.id == *id) {
                outcomes.set(id, "already_ended", None);
            }
        }
        for _ in 0..ROUNDS {
            listing.items.retain(Item::live);
            if self.stop_routines(&listing, &mut outcomes).await? {
                listing = self.targets(&scope, viewer, false).await?;
                listing.items.retain(Item::live);
            }
            let kept = kept_by_caller(&listing.items, caller.as_deref());
            let mut asked = false;
            listing.items.sort_by_key(|item| item.kind == Kind::Turn);
            for item in listing.items.iter().filter(|item| !kept.contains(&item.id)) {
                if let Some((node, input)) = &item.input {
                    asked = true;
                    match control.stop(node, input).await {
                        Ok(result) => outcomes.set(&item.id, result, None),
                        Err(reason) => outcomes.set(&item.id, "failed", Some(reason)),
                    }
                }
            }
            if asked {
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
        for outcome in &mut outcomes.0 {
            let live = listing.items.iter().any(|item| item.id == outcome.id);
            if outcome.result == "failed" && !live {
                (outcome.result, outcome.reason) = ("already_ended", None);
            }
        }
        for item in &listing.items {
            if kept.contains(&item.id) {
                outcomes.set(&item.id, "caller_turn", None);
            } else if !(outcomes.0.iter()).any(|o| o.id == item.id && o.result == "failed") {
                outcomes.set(&item.id, "unconfirmed", Some("still_running".into()));
            }
        }
        if let Scope::Item(id) = &scope
            && id.starts_with("delegation:")
            && let Some(child) = (outcomes.0.iter())
                .find(|o| o.id != *id && matches!(o.result, "stopped" | "cancelled_before_start"))
                .map(|o| o.result)
            && !listing.items.iter().any(|item| item.id == *id)
        {
            outcomes.set(id, child, None);
        }
        for source in listing.sources.iter().filter(|s| s.status != "ok") {
            let id = format!("node:{}", source.node);
            outcomes.set(&id, "unconfirmed", Some("node_unreachable".into()));
        }
        Ok(Some(outcomes.0))
    }

    async fn stop_routines(&self, listing: &Listing, outcomes: &mut Outcomes) -> Result<bool> {
        let mut stopped = false;
        for item in &listing.items {
            let Some(id) = item.id.strip_prefix("routine:") else {
                continue;
            };
            stopped = true;
            match self.store.stop_routine(id).await? {
                RoutineStop::Stopped => outcomes.set(&item.id, "stopped", None),
                RoutineStop::AlreadyEnded => outcomes.set(&item.id, "already_ended", None),
                RoutineStop::AdmissionUnsettled => {
                    let reason = Some("input_admission_in_progress".into());
                    outcomes.set(&item.id, "unconfirmed", reason);
                }
            }
        }
        Ok(stopped)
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
