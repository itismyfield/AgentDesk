use std::net::SocketAddr;

use adk_engine::api_caller_observability::{AuthStrength, RequestPrincipal};
use serde_json::json;
use sqlx::PgPool;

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

impl AnnounceActor {
    pub fn from_http(principal: Option<&RequestPrincipal>, peer: Option<SocketAddr>) -> Self {
        if principal.is_some_and(|principal| principal.auth_strength == AuthStrength::ServerAdmin) {
            Self::ServerAdmin
        } else if peer.is_some_and(|addr| addr.ip().is_loopback()) {
            Self::Loopback
        } else {
            Self::Unauthenticated
        }
    }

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
    // A cached duplicate response can carry the ID of an earlier post.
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
    let actor: String = match actor {
        AnnounceActor::ServerAdmin => "api:server-admin".into(),
        AnnounceActor::Loopback => "api:loopback".into(),
        AnnounceActor::Unauthenticated => {
            detail["auth_strength"] = json!("none");
            "api:unauthenticated".into()
        }
        #[cfg(unix)]
        AnnounceActor::CliUid(uid) => format!("cli:uid:{uid}"),
        #[cfg(not(unix))]
        AnnounceActor::UnauthenticatedCli => {
            detail["auth_strength"] = json!("none");
            "cli:unauthenticated".into()
        }
    };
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
