pub mod admission;
pub mod agy_input;
pub mod audit_receipts;
pub mod episode;

use sqlx::PgPool;

use crate::db::imsg_reply::{bind_episode, bind_queued, release_episode};

pub use admission::AdmissionInput;

pub const UNBOUND: &str = "reply_unbound";

#[derive(Clone)]
pub struct AdmissionBinding {
    pool: PgPool,
    origin_id: String,
}

fn committed(result: Result<bool, sqlx::Error>, step: &str) -> bool {
    result.unwrap_or_else(|error| {
        tracing::warn!(%error, step, "Admission binding not committed");
        false
    })
}

impl AdmissionBinding {
    pub fn new(pool: PgPool, origin_id: &str) -> Self {
        let origin_id = origin_id.to_string();
        Self { pool, origin_id }
    }

    pub async fn bind_episode(&self, episode: &str) -> bool {
        let bound = bind_episode(&self.pool, &self.origin_id, episode).await;
        committed(bound, "episode")
    }

    pub async fn release_episode(&self, episode: &str) -> bool {
        let released = release_episode(&self.pool, &self.origin_id, episode).await;
        committed(released, "release")
    }

    pub async fn bind_queued(&self, queued_message_id: u64) -> bool {
        let queued = queued_message_id.to_string();
        committed(
            bind_queued(&self.pool, &self.origin_id, &queued).await,
            "queue",
        )
    }
}

pub fn channel_role() -> Option<std::ffi::OsString> {
    std::env::var_os("ADK_IMESSAGE_CHANNEL")
        .filter(|path| !path.is_empty() && !crate::config::test_instance::requested())
}

#[cfg(test)]
mod tests {
    use super::admission::request_hash;
    use super::*;

    #[test]
    fn hash_tracks_delivered_text_and_canonical_identity() {
        let mut input = AdmissionInput {
            origin_id: "Case-Preserved-GUID",
            agent_id: "agent-a",
            provider: "claude",
            channel_id: 7,
            author_id: 9,
            source: " imessage ",
            text: " text \n",
        };
        let hash = request_hash(&input);
        input.source = "imessage";
        input.text = "text";
        assert_eq!(request_hash(&input), hash);
        input.text = "text changed";
        assert_ne!(request_hash(&input), hash);
        input.text = "text";
        input.author_id = 10;
        assert_ne!(request_hash(&input), hash);
        input.author_id = 9;
        input.channel_id = 8;
        assert_ne!(request_hash(&input), hash);
    }
}
