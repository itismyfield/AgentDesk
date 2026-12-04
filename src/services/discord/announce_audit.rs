use serde_json::json;
use sqlx::PgPool;

use crate::api_caller_observability::AuthStrength;

#[derive(Clone, Copy, Debug)]
pub(crate) enum AnnounceActor {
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
    pub(crate) fn direct_cli() -> Self {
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
    if let Err(error) = sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
         VALUES ('channel', $1, 'inject', $2, $3)",
    )
    .bind(&channel_id)
    .bind(actor)
    .bind(detail)
    .execute(pool)
    .await
    {
        tracing::warn!(channel_id, message_id, %error, "announce audit insert failed");
    }
}
