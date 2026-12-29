use crate::domain::provider::ProviderKind;
use crate::services::session_host::{hosted::external_probe, thread_host};
use crate::services::tui_o::cutover;
use sqlx::PgPool;

pub(crate) enum Wait {
    Registration,
    Other,
}

pub(crate) async fn waiting(pool: &PgPool, channel: u64, provider: &ProviderKind) -> Option<Wait> {
    let state=sqlx::query_as::<_,(bool,bool)>("SELECT e.release_requested AND e.bind_state<>'released',e.bind_state='registered' AND COALESCE(s.hosted_execution->>'state','retired')='retired'
        FROM external_threads e LEFT JOIN sessions s ON s.channel_id=e.thread_id
        WHERE e.thread_id=$1 AND e.bind_state IS NOT NULL")
        .bind(channel.to_string()).fetch_optional(pool).await;
    match state {
        Ok(None | Some((false, false))) => None,
        Ok(Some((false, true))) => {
            let name = provider.as_str();
            let remote = cutover::intake_route::remote_writer(name, channel)
                .zip(cutover::intake_route::routed_home(name, channel))
                .is_some_and(|(writer, (_, home))| writer.owner == home);
            (!remote && !external_probe::available(channel, name).await)
                .then_some(Wait::Registration)
        }
        _ => Some(Wait::Other),
    }
}

pub(crate) async fn window_wait(pool: &PgPool, id: u64, provider: &ProviderKind) -> bool {
    if thread_host::registration(id).is_none()
        || !matches!(waiting(pool, id, provider).await, Some(Wait::Registration))
    {
        return false;
    }
    let name = provider.as_str().to_owned();
    tokio::task::spawn_blocking(move || external_probe::original_matches(id, &name))
        .await
        .is_ok_and(|same| same == Some(true))
}
