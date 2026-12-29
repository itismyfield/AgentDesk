use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, load_hosted_execution_pg,
};
use crate::domain::provider::ProviderKind;

pub(super) fn channel_identity<'a>(
    hash: &'a str,
    channel: &'a str,
) -> CanonicalSessionIdentity<'a> {
    CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: hash,
        channel_id: channel,
    }
}

pub(super) async fn lookup_hosted(
    pool: &sqlx::PgPool,
    hash: &str,
    provider: &str,
    channel: &str,
) -> HostedLookup {
    let identity = channel_identity(hash, channel);
    load_hosted_execution_pg(pool, HostedLookupKey::Canonical { provider, identity }).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::chat) struct HookCanonicalIdentity<'a> {
    pub(in crate::services::chat) identity_kind: &'static str,
    pub(in crate::services::chat) discord_token_hash: &'a str,
}

pub(in crate::services::chat) fn identity_for_session_key<'a>(
    session_key: &str,
    provider: &ProviderKind,
    expected_token_hash: &'a str,
    scheduled_snapshot: bool,
) -> Option<HookCanonicalIdentity<'a>> {
    let parsed = super::session_identity::SessionIdentity::parse(session_key)?;
    if parsed.provider_from_key.as_deref() != Some(provider.as_str())
        || parsed.token_hash.as_deref() != Some(expected_token_hash)
    {
        return None;
    }
    Some(HookCanonicalIdentity {
        identity_kind: if scheduled_snapshot {
            SessionIdentityKind::ScheduledSnapshot.as_str()
        } else {
            SessionIdentityKind::DiscordChannel.as_str()
        },
        discord_token_hash: expected_token_hash,
    })
}

pub(super) fn thread_channel_id(channel_name: &str) -> Option<u64> {
    let (_, id) = crate::domain::provider::naming::parse_thread_channel_name(channel_name)?;
    id.parse().ok()
}

#[cfg(test)]
#[path = "canonical/tests"]
mod tests {
    use super::identity_for_session_key;
    use crate::domain::provider::ProviderKind;

    #[test]
    fn provider_and_token_are_independent_canonical_dimensions() {
        let key = "claude/discord_0123456789abcdef/host:AgentDesk-claude-general";
        let identity = identity_for_session_key(
            key,
            &ProviderKind::Claude,
            "discord_0123456789abcdef",
            false,
        )
        .expect("namespaced locator matches");
        assert_eq!(identity.identity_kind, "discord_channel");
        assert_eq!(identity.discord_token_hash, "discord_0123456789abcdef");

        assert!(
            identity_for_session_key(key, &ProviderKind::Codex, "discord_0123456789abcdef", false,)
                .is_none()
        );
        assert!(
            identity_for_session_key(
                key,
                &ProviderKind::Claude,
                "discord_fedcba9876543210",
                false,
            )
            .is_none()
        );
    }

    #[test]
    fn scheduled_snapshot_kind_is_explicit() {
        let key = "claude/discord_0123456789abcdef/host:AgentDesk-claude-scheduled";
        let identity =
            identity_for_session_key(key, &ProviderKind::Claude, "discord_0123456789abcdef", true)
                .expect("namespaced locator matches");
        assert_eq!(identity.identity_kind, "scheduled_snapshot");
    }
}

#[cfg(test)]
#[path = "canonical/krx_services_dl_tests.rs"]
pub(crate) mod krx_services_dl_tests;
