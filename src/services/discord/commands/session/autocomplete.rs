use crate::services::chat::ids;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::domain::ids::ChannelId;
use poise::serenity_prelude::CreateAutocompleteResponse;

use super::super::super::formatting::Context;
use super::super::autocomplete::{authorized, complete, query_deadline};
#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
use crate::db::dispatched_sessions::{
    load_live_bound_session_ids_pg, load_session_rebind_context_pg,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::actions::resume_key::resume_key;
#[cfg(unix)]
use crate::services::chat::previous_provider_session::canonical_lookup;
use crate::services::session_resume::catalog;
use adk_engine::services::session_selector_validity::agy_transcript;

pub(in crate::services::chat::actions) const PROVIDERS: [ProviderKind; 3] = [
    ProviderKind::Claude,
    ProviderKind::Codex,
    ProviderKind::Antigravity,
];
pub(in crate::services::chat::actions) fn selectable_providers(
    current: &ProviderKind,
    can_switch: bool,
) -> impl Iterator<Item = ProviderKind> + '_ {
    PROVIDERS
        .into_iter()
        .filter(move |p| can_switch || p == current)
}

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

pub async fn session_choices(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    partial: &str,
    deadline: Instant,
) -> Option<Vec<(String, String)>> {
    let pool = shared.pg_pool.as_ref()?;
    #[cfg(unix)]
    use crate::domain::provider::SessionFile::*;
    #[cfg(unix)]
    let (key, recorded) = match provider.session_feature(|f| f.resume).ok()? {
        Conversations if *provider == ProviderKind::Antigravity => {
            agy_recorded(shared, channel).await?
        }
        Conversations => return None,
        Projects | Rollouts => (resume_key(shared, channel, provider).await?, None),
    };
    #[cfg(not(unix))]
    let (key, recorded) = (
        resume_key(shared, channel, provider).await?,
        None::<(String, String)>,
    );
    let context = load_session_rebind_context_pg(pool, &key).await.ok()??;
    let cwd = recorded
        .as_ref()
        .map(|(_, cwd)| cwd.clone())
        .or(context.cwd)?;
    let mut live = load_live_bound_session_ids_pg(pool).await.ok()?;
    let recorded = recorded.and_then(|(native, cwd)| {
        let transcript = agy_transcript(&native).ok()?;
        if transcript.is_some_and(|(_, expired)| expired) {
            return None;
        }
        let worktree = Path::new(&cwd).file_name()?.to_string_lossy();
        live.insert(native.clone());
        Some((format!("기록된 대화 · {worktree}"), native))
    });
    let choices = catalog::provider_choices(
        provider.clone(),
        channel.get(),
        cwd,
        context.claude_session_id,
        live,
        partial.to_owned(),
        deadline - Duration::from_millis(200),
    )
    .await;
    Some(
        recorded
            .into_iter()
            .chain(
                choices
                    .into_iter()
                    .map(|choice| (choice.label, choice.session_id)),
            )
            .collect(),
    )
}

#[cfg(unix)]
async fn agy_recorded(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> Option<(String, Option<(String, String)>)> {
    use crate::services::chat::agy_delivery::recorded_conversation;
    let provider = ProviderKind::Antigravity;
    let pool = shared.pg_pool.as_ref()?;
    let HostedLookup::Found(row) =
        canonical_lookup(pool, &shared.token_hash, &provider, channel).await
    else {
        return None;
    };
    let key = row.session_key()?.to_owned();
    let owner = crate::services::turn_host::expected_owner(&provider, channel.get(), Some(&key))?;
    let HostedRecord::Known(record) = row.record else {
        return None;
    };
    if record.owner != owner {
        return None;
    }
    let recorded = tokio::task::spawn_blocking(move || {
        recorded_conversation(&record).filter(|(_, cwd)| Path::new(cwd).is_dir())
    })
    .await
    .ok()?;
    Some((key, recorded))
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
