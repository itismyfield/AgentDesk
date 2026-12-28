use poise::serenity_prelude::ChannelId;

use super::runtime_guide::{Bindings, Rendered, render_section};
use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::{
    channel_has_agent_binding, known_thread_parent,
};
use crate::services::discord::UserRecord;
use crate::services::discord::response_sanitizer::PromptSection;
use crate::services::session_host::thread_host::{PolicyHost, parent_policy};

pub struct ChannelContext {
    direct: bool,
    name: Option<String>,
    category: Option<String>,
    provider: Option<String>,
    literal: Option<String>,
}

impl ChannelContext {
    pub fn new(
        name: Option<&str>,
        category: Option<&str>,
        provider: &ProviderKind,
        direct: bool,
    ) -> Self {
        Self {
            direct,
            name: name.filter(|_| !direct).map(str::to_owned),
            category: category.map(str::to_owned),
            provider: Some(provider.as_str().to_owned()),
            literal: None,
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl From<&str> for ChannelContext {
    fn from(context: &str) -> Self {
        Self {
            direct: context.trim() == "Discord context: DM",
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

fn session_choices(provider: Option<&str>, channel: ChannelId) -> bool {
    if provider != Some(ProviderKind::Claude.as_str()) {
        return false;
    }
    let PolicyHost::Hosted {
        endpoint,
        via_parent,
    } = parent_policy(channel.get())
    else {
        return false;
    };
    crate::services::session_host::registry::reports_choice_windows(endpoint.host)
        && channel_has_agent_binding(via_parent.map_or(channel, ChannelId::new), None)
}

impl ChannelVm<'_> {
    pub(super) fn render(&self) -> Option<Rendered> {
        let direct = self.context.direct;
        let choices = !direct && session_choices(self.context.provider.as_deref(), self.id);
        let values = Bindings::default()
            .value("legacy_context", self.context.literal.clone())
            .value("channel_id", Some(self.id.get().to_string()))
            .value("channel.name", self.context.name.clone())
            .value("channel.category", self.context.category.clone())
            .value(
                "channel.parent_id",
                known_thread_parent(self.id).map(|parent| parent.to_string()),
            )
            .value("current_path", Some(self.current_path.to_owned()))
            .value("provider", self.context.provider.clone())
            .value("profile", Some(self.profile.to_owned()))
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
