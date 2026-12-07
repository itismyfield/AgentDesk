use adk_engine::api_caller_observability::AuthStrength;
use serde_json::json;
use sqlx::PgPool;

use crate::db::discord_audit::{self, Event};

#[derive(Clone, Copy, Debug)]
pub enum AnnounceActor {
    ServerAdmin,
    Loopback,
    Unauthenticated,
    #[cfg(unix)]
    CliUid(libc::uid_t),
    #[cfg(not(unix))]
    UnauthenticatedCli,
}

impl From<AuthStrength> for AnnounceActor {
    fn from(strength: AuthStrength) -> Self {
        match strength {
            AuthStrength::ServerAdmin => Self::ServerAdmin,
            AuthStrength::Loopback => Self::Loopback,
            AuthStrength::None | AuthStrength::TailnetPeer => Self::Unauthenticated,
        }
    }
}

impl AnnounceActor {
    pub fn direct_cli() -> Self {
        #[cfg(unix)]
        {
            // SAFETY: geteuid takes no arguments and returns this process's effective UID.
            Self::CliUid(unsafe { libc::geteuid() })
        }
        #[cfg(not(unix))]
        Self::UnauthenticatedCli
    }
}

pub(super) async fn record_post(
    pool: &PgPool,
    actor: AnnounceActor,
    channel_id: u64,
    message_id: &str,
    delivery: Option<&str>,
) {
    // Duplicate receipts also carry a message ID, so require a fresh delivery outcome.
    if message_id.is_empty()
        || !matches!(
            delivery,
            None | Some("truncated" | "minimal_fallback" | "chunked" | "summary+txt")
        )
    {
        return;
    }

    let channel_id = channel_id.to_string();
    let mut detail = json!({
        "channel_id": channel_id,
        "message_id": message_id,
        "outcome": "discord_posted",
    });
    let (actor, unauthenticated): (String, bool) = match actor {
        AnnounceActor::ServerAdmin => ("api:server-admin".into(), false),
        AnnounceActor::Loopback => ("api:loopback".into(), false),
        AnnounceActor::Unauthenticated => ("api:unauthenticated".into(), true),
        #[cfg(unix)]
        AnnounceActor::CliUid(uid) => (format!("cli:uid:{uid}"), false),
        #[cfg(not(unix))]
        AnnounceActor::UnauthenticatedCli => ("cli:unauthenticated".into(), true),
    };
    if unauthenticated {
        detail["auth_strength"] = json!("none");
    }
    let key = format!("inject:{channel_id}:{message_id}");
    let event = Event {
        key: &key,
        entity_type: "channel",
        entity_id: &channel_id,
        action: "inject",
        actor: &actor,
        detail,
    };
    match discord_audit::stage(pool, event).await {
        Ok(discord_audit::StageOutcome::Staged) => {}
        Ok(discord_audit::StageOutcome::Spooled) => {
            tracing::warn!(
                channel_id,
                message_id,
                "announce audit spooled locally for deferred recovery"
            );
            return;
        }
        Err(error) => {
            tracing::error!(channel_id, message_id, %error, "could not stage confirmed announce audit");
            return;
        }
    }
    if let Err(error) = discord_audit::publish_pending(pool, Some(&key)).await {
        tracing::warn!(channel_id, message_id, %error, "announce audit publication deferred");
    }
}
