use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

#[derive(Default)]
pub struct PriorSelectorCwds {
    pub(in crate::services::discord) slots:
        dashmap::DashMap<ChannelId, Arc<tokio::sync::Mutex<Option<SelectorSource>>>>,
}

pub(in crate::services::discord) struct SelectorSource {
    pub key: String,
    pub provider: String,
    pub selector: String,
    pub cwd: String,
}

impl SelectorSource {
    pub fn matches(&self, key: &str, provider: &ProviderKind, selector: &str) -> bool {
        self.key == key && self.provider == provider.as_str() && self.selector == selector
    }
}
