#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardPostReconcile {
    Found(u64),
    Missing(String),
    Ambiguous(String),
    Transient(String),
    Permanent(String),
}

#[derive(Clone)]
pub struct CardBot {
    pub(in crate::services::chat) key: String,
}

impl CardBot {
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into() }
    }
}

#[derive(Clone, Default)]
pub struct CardDeliveryClients {
    pub(super) bots: Vec<CardBot>,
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
    fn message_limit(&self) -> usize {
        crate::domain::message_split::DISCORD_MSG_LIMIT
    }

    async fn post_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        content: &str,
        nonce: &str,
        status: Option<&'static str>,
    ) -> Result<u64, TaskCardTransportError>;

    async fn edit_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        message_id: u64,
        content: &str,
        status: Option<&'static str>,
    ) -> Result<(), TaskCardTransportError>;

    async fn delete_card(
        &self,
        bot: &CardBot,
        channel_id: u64,
        message_id: u64,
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
