use super::*;
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
use crate::services::discord::inflight::removal::{journal_completed, refresh_journals};
use crate::services::discord::outbound::o_writer_io::agy::AgyProjection;

pub(in crate::services::discord::runtime_bootstrap) async fn refresh(shared: &Arc<SharedData>) {
    if shared.provider != ProviderKind::Antigravity {
        return;
    }
    let pending = match refresh_journals().await {
        Ok(pending) => pending,
        Err(error) => {
            tracing::warn!(%error, "agy journal scan held");
            return;
        }
    };
    if pending.is_empty() {
        return;
    }
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return;
    };
    let provider = shared.provider.as_str();
    let bot = match owner_port::identity(provider, &http).await {
        Ok(bot) => bot,
        Err(error) => {
            tracing::warn!(%error, "agy journal REST identity held");
            return;
        }
    };
    let scope = shared.pg_pool.clone().map(|pool| Scope {
        pool,
        provider: provider.into(),
    });
    let port = scoped_port(http, bot, scope.clone());
    let leases = ChannelLeases::from_shared(shared.clone());
    let projection = AgyProjection(shared.clone());
    let local = if pending.iter().any(|item| item.routed()) {
        let snapshot = crate::services::tui_o::cutover::boot_snapshot();
        local_id(
            snapshot.as_ref().and_then(|s| s.configured_id()),
            SELF_ID_WAIT,
        )
        .await
        .ok()
    } else {
        None
    };
    for journal in pending {
        let result = journal
            .resume(
                &root,
                scope.as_ref(),
                local.as_deref(),
                &*port,
                &leases,
                &projection,
            )
            .await;
        match result {
            Ok(()) => journal_completed(&journal),
            Err(error) => {
                tracing::warn!(channel_id = journal.lease.key.destination.get(), turn = journal.lease.key.id.get(), %error, "agy recorded replay held")
            }
        }
    }
}
