use std::sync::Mutex;

use crate::services::tui_o::writer::{DeliveryLease, DiscordPort, PostOutcome, SeenMessage};

#[derive(Default)]
pub struct Port {
    pub(super) posts: Mutex<Vec<String>>,
}

impl Port {
    pub fn posts(&self) -> Vec<String> {
        self.posts.lock().unwrap().clone()
    }
}

impl DiscordPort for Port {
    fn bot_id(&self) -> u64 {
        42
    }

    fn post(
        &self,
        _channel: u64,
        content: String,
    ) -> impl std::future::Future<Output = PostOutcome> + Send + 'static {
        let mut posts = self.posts.lock().unwrap();
        posts.push(content.clone());
        let (id, author_id) = (1000 + posts.len() as u64, 42);
        drop(posts);
        let message = SeenMessage {
            id,
            author_id,
            content,
        };
        std::future::ready(PostOutcome::Created(message))
    }

    /// A readable channel where only another author spoke after `after`.
    async fn history_after(&self, _channel: u64, after: u64) -> Result<Vec<SeenMessage>, String> {
        let (id, author_id, content) = (after + 1, 7, "chatter".to_owned());
        Ok(vec![SeenMessage {
            id,
            author_id,
            content,
        }])
    }

    async fn message(&self, _channel: u64, _id: u64) -> Result<Option<SeenMessage>, String> {
        Ok(None)
    }
}

pub struct Lease;

impl DeliveryLease for Lease {
    type Held = ();

    fn try_acquire(&self, _channel: u64, _serial: u64) -> Option<()> {
        Some(())
    }
}
