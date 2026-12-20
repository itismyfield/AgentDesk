use poise::serenity_prelude::CreateAutocompleteResponse;

use super::super::super::Context;
use super::super::autocomplete::{authorized, complete, query_deadline};
use crate::db::dispatched_sessions::{
    load_live_bound_session_ids_pg, load_session_rebind_context_pg,
};
use crate::services::session_resume::catalog;

pub(super) async fn autocomplete_session(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    let deadline = query_deadline(ctx).await;
    complete(ctx, partial, async {
        if !authorized(ctx).await {
            return Vec::new();
        }
        let shared = &ctx.data().shared;
        let Some(pool) = shared.pg_pool.as_ref() else {
            return Vec::new();
        };
        let Some(key) = crate::services::discord::adk_session::build_adk_session_key(
            shared,
            ctx.channel_id(),
            &ctx.data().provider,
            None,
        )
        .await
        else {
            return Vec::new();
        };
        let Ok(Some(context)) = load_session_rebind_context_pg(pool, &key).await else {
            return Vec::new();
        };
        let Some(cwd) = context.cwd else {
            return Vec::new();
        };
        let Ok(live) = load_live_bound_session_ids_pg(pool).await else {
            return Vec::new();
        };
        let partial = partial.to_string();
        let Some(kind) = crate::services::tui_o::cutover::intake_route::provider_kind(
            ctx.data().provider.as_str(),
        ) else {
            return Vec::new();
        };
        let channel = ctx.channel_id().get();
        tokio::task::spawn_blocking(move || {
            catalog::provider_choices(
                kind,
                channel,
                &cwd,
                context.claude_session_id.as_deref(),
                &live,
                &partial,
                deadline - std::time::Duration::from_millis(200),
            )
        })
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|choice| (choice.label, choice.session_id))
        .collect()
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
            .get(&ctx.channel_id())
            .and_then(|session| session.current_path.as_ref())
            .map(|path| (format!("현재 작업 · {path}"), path.clone()))
            .into_iter()
            .collect()
    })
    .await
}
