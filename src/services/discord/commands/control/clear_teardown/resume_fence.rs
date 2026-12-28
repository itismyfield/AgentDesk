use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::super::ClearReport;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::provider_resume_fence;
use crate::domain::provider::ProviderKind;
use crate::services::discord::SharedData;

pub(in crate::services::discord) async fn set_channel(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    report: &mut ClearReport,
) {
    let host = crate::services::discord::admin_host_guard::host_decision_of;
    if *provider != ProviderKind::Claude
        || host(shared, provider, channel.get()).await
            == crate::services::session_host::host_decision::HostDecision::Unconfigured
    {
        return;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        report.fail("provider_resume_fence", "postgres pool unavailable");
        return;
    };
    let Some(key) =
        super::super::resolve_session_key_for_clear(http, shared, channel, provider).await
    else {
        report.fail(
            "provider_resume_fence",
            "no session key resolved for the channel",
        );
        return;
    };
    let channel_key = channel.get().to_string();
    let write = || async {
        provider_resume_fence::set_for_channel_pg(
            pool,
            provider.as_str(),
            CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &shared.token_hash,
                channel_id: &channel_key,
            },
            &key,
        )
        .await
        .map_err(anyhow::Error::msg)
    };
    if report
        .attempt("provider_resume_fence", write)
        .await
        .is_some()
    {
        report.conversation_reset = true;
    }
}
