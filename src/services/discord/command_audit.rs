use std::io;

use adk_engine::api_caller_observability::AuthStrength;
use adk_runtime::services::session_forwarding::unverified_actor;
use serde_json::json;
use sqlx::PgPool;

use crate::db::discord_audit::{self, Event, PrePostIntent};

#[derive(Clone, Debug)]
pub enum CommandActor {
    ServerAdmin,
    Loopback,
    Unauthenticated(Option<String>),
}

impl CommandActor {
    pub fn new(strength: AuthStrength, claimed: Option<String>) -> Self {
        match strength {
            AuthStrength::ServerAdmin => Self::ServerAdmin,
            AuthStrength::Loopback => Self::Loopback,
            AuthStrength::None | AuthStrength::TailnetPeer => Self::Unauthenticated(claimed),
        }
    }
}

pub struct CommandPostIntent<'a> {
    pool: &'a PgPool,
    event_key: String,
    channel_id: String,
    actor: String,
    unauthenticated: bool,
    intent: PrePostIntent,
}

/// Persists a pre-post intent before Discord delivery so a crash after posting
/// cannot lose the verified actor and target channel.
pub async fn begin_post<'a>(
    pool: &'a PgPool,
    actor: CommandActor,
    channel_id: u64,
) -> io::Result<CommandPostIntent<'a>> {
    let channel_id = channel_id.to_string();
    let (actor, unauthenticated) = match actor {
        CommandActor::ServerAdmin => ("api:server-admin".into(), false),
        CommandActor::Loopback => ("api:loopback".into(), false),
        CommandActor::Unauthenticated(claimed) => (unverified_actor(claimed.as_deref()), true),
    };
    let event_key = format!("inject:{channel_id}:attempt:{}", uuid::Uuid::new_v4());
    let mut detail = json!({
        "channel_id": channel_id,
        "outcome": "post_attempted",
    });
    if unauthenticated {
        detail["auth_strength"] = json!("none");
    }
    let event = Event {
        key: &event_key,
        entity_type: "channel",
        entity_id: &channel_id,
        action: "inject",
        actor: &actor,
        detail,
    };
    let intent = discord_audit::record_intent(pool, event).await?;
    Ok(CommandPostIntent {
        pool,
        event_key,
        channel_id,
        actor,
        unauthenticated,
        intent,
    })
}

impl CommandPostIntent<'_> {
    pub async fn discard(self) {
        if let Err(error) = self.intent.retire().await {
            tracing::warn!(
                channel_id = self.channel_id,
                %error,
                "could not retire discarded command audit intent"
            );
        }
    }

    pub async fn finish_post(self, message_id: &str, delivery: Option<&str>) {
        // Duplicate receipts also carry a message ID, so require a fresh delivery outcome.
        if message_id.is_empty()
            || !matches!(
                delivery,
                None | Some("truncated" | "minimal_fallback" | "chunked" | "summary+txt")
            )
        {
            self.discard().await;
            return;
        }

        let mut detail = json!({
            "channel_id": self.channel_id,
            "message_id": message_id,
            "outcome": "discord_posted",
        });
        if self.unauthenticated {
            detail["auth_strength"] = json!("none");
        }
        let event = Event {
            key: &self.event_key,
            entity_type: "channel",
            entity_id: &self.channel_id,
            action: "inject",
            actor: &self.actor,
            detail,
        };
        match discord_audit::stage(self.pool, event).await {
            Ok(discord_audit::StageOutcome::Staged) => {}
            Ok(discord_audit::StageOutcome::Spooled) => {
                tracing::warn!(
                    channel_id = self.channel_id,
                    message_id,
                    "command audit spooled locally for deferred recovery"
                );
            }
            Err(error) => {
                // Keep the pre-post intent on disk so recovery still restores the attempt.
                tracing::error!(
                    channel_id = self.channel_id,
                    message_id,
                    %error,
                    "could not stage confirmed command audit"
                );
                return;
            }
        }
        if let Err(error) = self.intent.retire().await {
            tracing::warn!(
                channel_id = self.channel_id,
                message_id,
                %error,
                "could not retire finalized command audit intent"
            );
        }
    }
}
