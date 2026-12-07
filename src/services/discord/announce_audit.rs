use adk_engine::api_caller_observability::AuthStrength;
use serde_json::json;
use sqlx::PgPool;

use crate::db::discord_audit::{self, Event, PrePostIntent};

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

fn actor_label(actor: AnnounceActor) -> (String, bool) {
    match actor {
        AnnounceActor::ServerAdmin => ("api:server-admin".into(), false),
        AnnounceActor::Loopback => ("api:loopback".into(), false),
        AnnounceActor::Unauthenticated => ("api:unauthenticated".into(), true),
        #[cfg(unix)]
        AnnounceActor::CliUid(uid) => (format!("cli:uid:{uid}"), false),
        #[cfg(not(unix))]
        AnnounceActor::UnauthenticatedCli => ("cli:unauthenticated".into(), true),
    }
}

pub struct AnnouncePostIntent<'a> {
    pool: &'a PgPool,
    event_key: String,
    channel_id: String,
    actor: String,
    unauthenticated: bool,
    intent: Option<PrePostIntent>,
}

/// Persists a pre-post intent before Discord delivery so a crash after posting
/// cannot lose the verified actor and target channel.
pub async fn begin_post<'a>(
    pool: &'a PgPool,
    actor: AnnounceActor,
    channel_id: u64,
) -> AnnouncePostIntent<'a> {
    let channel_id = channel_id.to_string();
    let (actor, unauthenticated) = actor_label(actor);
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
    let intent = match discord_audit::record_intent(pool, event).await {
        Ok(intent) => Some(intent),
        Err(error) => {
            tracing::error!(
                channel_id,
                %error,
                "could not persist pre-post announce audit intent"
            );
            None
        }
    };
    AnnouncePostIntent {
        pool,
        event_key,
        channel_id,
        actor,
        unauthenticated,
        intent,
    }
}

impl AnnouncePostIntent<'_> {
    pub async fn discard(self) {
        if let Some(intent) = self.intent
            && let Err(error) = intent.retire().await
        {
            tracing::warn!(
                channel_id = self.channel_id,
                %error,
                "could not retire discarded announce audit intent"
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
                    "announce audit spooled locally for deferred recovery"
                );
            }
            Err(error) => {
                // Keep the pre-post intent on disk so recovery still restores the attempt.
                tracing::error!(
                    channel_id = self.channel_id,
                    message_id,
                    %error,
                    "could not stage confirmed announce audit"
                );
                return;
            }
        }
        if let Some(intent) = self.intent
            && let Err(error) = intent.retire().await
        {
            tracing::warn!(
                channel_id = self.channel_id,
                message_id,
                %error,
                "could not retire finalized announce audit intent"
            );
        }
    }
}
