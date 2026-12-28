#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardPostReconcile {
    Found(u64),
    Ambiguous(String),
    Transient(String),
    Permanent(String),
}

#[derive(Clone)]
pub struct CardBot {
    pub(in crate::services::discord) key: String,
}

impl CardBot {
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into() }
    }
}

#[derive(Clone, Default)]
pub struct CardDeliveryClients {
    bots: Vec<CardBot>,
}

impl CardDeliveryClients {
    pub fn new(bots: impl IntoIterator<Item = CardBot>) -> Self {
        let mut unique = Vec::<CardBot>::new();
        for bot in bots {
            if !unique.iter().any(|existing| existing.key == bot.key) {
                unique.push(bot);
            }
        }
        Self { bots: unique }
    }

    pub(super) fn for_event(&self, event: &super::TaskCardEvent) -> Option<&CardBot> {
        if event.payload.is_completion_card() {
            self.bots.first()
        } else {
            self.by_key(&super::provider_bot_key(&event.scope.provider))
        }
    }

    pub fn by_key(&self, key: &str) -> Option<&CardBot> {
        self.bots.iter().find(|bot| bot.key == key)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TaskCardTransportError {
    #[error("{0}")]
    Transient(String),
    #[error("{0}")]
    ConfirmedMissing(String),
    #[error("{0}")]
    Permanent(String),
}

#[allow(async_fn_in_trait)]
pub trait TaskCardTransport: Send + Sync {
    async fn post_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        content: &str,
        nonce: &str,
    ) -> Result<u64, TaskCardTransportError>;

    async fn edit_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        message_id: u64,
        content: &str,
    ) -> Result<(), TaskCardTransportError>;

    async fn reconcile_card_post(
        &self,
        _bot: &CardBot,
        _channel_id: u64,
        _nonce: &str,
        _content_hash: &str,
        _post_started_at: chrono::DateTime<chrono::Utc>,
    ) -> CardPostReconcile {
        CardPostReconcile::Ambiguous(
            "task-card transport cannot authoritatively reconcile an old POST".to_string(),
        )
    }
}
