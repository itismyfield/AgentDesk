use crate::services::chat::ids;
use poise::serenity_prelude::CreateAutocompleteResponse;

use super::super::super::formatting::Context;
use super::super::autocomplete::{authorized, complete, query_deadline};
use super::super::session_choices::{selectable_providers, session_choices};
use crate::domain::provider::ProviderKind;

pub(super) async fn autocomplete_session(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    let deadline = query_deadline(ctx).await;
    complete(ctx, partial, async {
        if !authorized(ctx).await {
            return Vec::new();
        }
        let data = ctx.data();
        let channel = ids::channel_id(ctx.channel_id());
        let can_switch = data.can_switch_ai(channel).await.unwrap_or(false);
        let query = async |p: ProviderKind| {
            let target = data
                .authorized_target(
                    channel,
                    ids::user_id(ctx.author().id),
                    &ctx.author().name,
                    &p,
                )
                .await
                .ok()?;
            let items = session_choices(&target.shared, &p, channel, partial, deadline).await?;
            Some(
                items
                    .into_iter()
                    .map(move |(label, id)| {
                        (
                            if can_switch {
                                format!("{} · {label}", p.display_name())
                            } else {
                                label
                            },
                            format!("{}|{id}", p.as_str()),
                        )
                    })
                    .enumerate(),
            )
        };
        let mut choices: Vec<_> =
            futures::future::join_all(selectable_providers(&data.provider, can_switch).map(query))
                .await
                .into_iter()
                .flatten()
                .flatten()
                .collect();
        choices.sort_by_key(|(rank, _)| *rank);
        choices.into_iter().map(|(_, choice)| choice).collect()
    })
    .await
}

pub(super) async fn autocomplete_cwd(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    complete(ctx, partial, async {
        if !authorized(ctx).await {
            return Vec::new();
        }
        let core = ctx.data().shared.core.lock().await;
        core.sessions
            .get(&ids::channel_id(ctx.channel_id()))
            .and_then(|session| session.current_path.as_ref())
            .map(|path| (format!("현재 작업 · {path}"), path.clone()))
            .into_iter()
            .collect()
    })
    .await
}
