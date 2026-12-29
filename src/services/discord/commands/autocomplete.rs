use super::super::{check_auth, formatting::Context};
use crate::services::discord::id_bridge;
use poise::serenity_prelude::{AutocompleteChoice, CreateAutocompleteResponse};
use std::{
    collections::HashSet,
    future::Future,
    time::{Duration, Instant},
};

struct InvocationBudget {
    deadline: Instant,
    routed: Option<String>,
}

pub(in crate::services::discord) async fn query_deadline(ctx: Context<'_>) -> Instant {
    if let Some(budget) = ctx.invocation_data::<InvocationBudget>().await {
        return budget.deadline;
    }
    let deadline = interaction_deadline(match ctx {
        poise::Context::Application(app) => Some(app.interaction.id),
        poise::Context::Prefix(_) => None,
    });
    ctx.set_invocation_data(InvocationBudget {
        deadline,
        routed: None,
    })
    .await;
    deadline
}

pub(in crate::services::discord) fn interaction_deadline(
    id: Option<poise::serenity_prelude::InteractionId>,
) -> Instant {
    let age = id.map_or(Duration::ZERO, |id| {
        Duration::from_millis(
            chrono::Utc::now()
                .timestamp_millis()
                .saturating_sub(id.created_at().timestamp_millis())
                .max(0) as u64,
        )
    });
    Instant::now() + Duration::from_millis(2300).saturating_sub(age)
}

pub(in crate::services::discord) async fn routed_name(ctx: Context<'_>) -> Option<String> {
    ctx.invocation_data::<InvocationBudget>()
        .await
        .and_then(|budget| budget.routed.clone())
}

pub(in crate::services::discord) async fn mark_routed(ctx: Context<'_>, name: Option<String>) {
    if let Some(mut budget) = ctx.invocation_data::<InvocationBudget>().await {
        budget.routed = name;
    }
}

pub(super) async fn authorized(ctx: Context<'_>) -> bool {
    let deadline = query_deadline(ctx).await;
    let check = check_auth(
        id_bridge::user_id(ctx.author().id),
        &ctx.author().name,
        &ctx.data().shared,
        &ctx.data().token,
    );
    tokio::time::timeout_at(deadline.into(), check)
        .await
        .unwrap_or(false)
}

pub(super) async fn complete(
    ctx: Context<'_>,
    partial: &str,
    candidates: impl Future<Output = Vec<(String, String)>>,
) -> CreateAutocompleteResponse {
    let deadline = query_deadline(ctx).await;
    let candidates = tokio::time::timeout_at(deadline.into(), candidates)
        .await
        .unwrap_or_default();
    let partial = partial.to_lowercase();
    let legacy = |value: &str| match (ctx.command().name.as_ref(), value) {
        ("skill", "health") => "show runtime health summary",
        ("skill", "status") => "show this channel session status",
        ("skill", "stop") => "stop current ai request",
        ("skill", "help") => "show command help",
        _ => "",
    };
    let mut seen = HashSet::new();
    let mut candidates: Vec<_> = candidates
        .into_iter()
        .filter(|(label, value)| {
            !value.is_empty()
                && value.chars().count() <= 100
                && (label.to_lowercase().contains(&partial)
                    || value.to_lowercase().contains(&partial)
                    || legacy(value).contains(&partial))
                && seen.insert(value.clone())
        })
        .collect();
    candidates.sort_by_cached_key(|(_, value)| {
        let value = value.to_lowercase();
        if value.starts_with(&partial) {
            0
        } else if value.contains(&partial) {
            1
        } else {
            2
        }
    });
    let choices = candidates
        .into_iter()
        .take(25)
        .map(|(label, value)| {
            let label = if label.trim().is_empty() {
                &value
            } else {
                &label
            };
            let label: String = label
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(100)
                .collect();
            AutocompleteChoice::new(label, value)
        })
        .collect();
    CreateAutocompleteResponse::new().set_choices(choices)
}
