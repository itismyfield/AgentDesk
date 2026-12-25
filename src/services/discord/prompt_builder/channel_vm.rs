use poise::serenity_prelude::ChannelId;

use super::runtime_guide::{Bindings, Rendered, render_section};
use crate::services::discord::UserRecord;
use crate::services::discord::response_sanitizer::PromptSection;
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HostKind, registry, thread_host};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChannelKind {
    Channel,
    Direct,
}

pub struct ChannelContext {
    kind: ChannelKind,
    name: Option<String>,
    category: Option<String>,
    provider: Option<ProviderKind>,
    literal: Option<String>,
}

impl ChannelContext {
    pub fn new(
        name: Option<&str>,
        category: Option<&str>,
        provider: &ProviderKind,
        direct: bool,
    ) -> Self {
        let kind = if direct {
            ChannelKind::Direct
        } else {
            ChannelKind::Channel
        };
        Self {
            kind,
            name: name
                .filter(|_| kind != ChannelKind::Direct)
                .map(str::to_owned),
            category: category.map(str::to_owned),
            provider: Some(provider.clone()),
            literal: None,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl From<&str> for ChannelContext {
    fn from(context: &str) -> Self {
        Self {
            kind: if context.trim() == "Discord context: DM" {
                ChannelKind::Direct
            } else {
                ChannelKind::Channel
            },
            name: None,
            category: None,
            provider: None,
            literal: Some(context.to_owned()),
        }
    }
}

pub(super) struct ChannelVm<'a> {
    pub(super) context: ChannelContext,
    pub(super) participants: &'a [UserRecord],
    pub(super) current_path: &'a str,
    pub(super) id: ChannelId,
    pub(super) profile: &'static str,
    pub(super) docs: bool,
}

impl ChannelVm<'_> {
    pub(super) fn render(&self, cards: bool) -> Option<Rendered> {
        let direct = self.context.kind == ChannelKind::Direct;
        let cards = cards && !direct;
        let provider = self.context.provider.as_ref();
        let choices = cards
            && cfg!(unix)
            && provider == Some(&ProviderKind::Claude)
            && matches!(
                thread_host::parent_policy(self.id.get()),
                thread_host::PolicyHost::Hosted { endpoint, .. }
                    if matches!(endpoint.host, HostKind::HerdrCore | HostKind::Rex)
                        && registry::takes_turns(endpoint.host, &ProviderKind::Claude)
            );
        let values = Bindings::default()
            .value("legacy_context", self.context.literal.clone())
            .value("channel_id", Some(self.id.get().to_string()))
            .value("channel.name", self.context.name.clone())
            .value("channel.category", self.context.category.clone())
            .value("current_path", Some(self.current_path.to_owned()))
            .value("provider", provider.map(|p| p.as_str().to_owned()))
            .value("profile", Some(self.profile.to_owned()))
            .flag("channel.cards", cards)
            .flag("channel.session_choices", choices)
            .flag("dm", direct)
            .flag("workspace.docs", self.docs)
            .rows(
                "participants",
                ["participant.label", "participant.requester"],
                self.participants.iter().map(|user| {
                    [
                        Some(user.label()),
                        (direct && self.participants.len() == 1).then(|| "true".to_owned()),
                    ]
                }),
            );
        render_section(PromptSection::Base, &values)
    }
}
