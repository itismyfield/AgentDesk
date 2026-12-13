use super::layer_rendering::workspace_has_agentdesk_docs_with;
use super::manifest::prompt_manifest_profile;
use super::runtime_guide::{Bindings, Rendered, render_section};
use super::{ChannelId, PromptProfiles, SharedPromptProfile, UserRecord};
use crate::services::discord::response_sanitizer::PromptSection;
use crate::services::provider::ProviderKind;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChannelKind {
    Channel,
    Direct,
    Thread,
}

pub struct ChannelContext {
    kind: ChannelKind,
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
        thread: bool,
    ) -> Self {
        let kind = if thread {
            ChannelKind::Thread
        } else if direct {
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
            provider: Some(provider.as_str().to_owned()),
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
    context: ChannelContext,
    participants: &'a [UserRecord],
    current_path: &'a str,
    id: ChannelId,
    profiles: PromptProfiles,
    pub(super) docs: bool,
}

impl<'a> ChannelVm<'a> {
    pub(super) fn new(
        context: ChannelContext,
        participants: &'a [UserRecord],
        current_path: &'a str,
        id: ChannelId,
        profiles: PromptProfiles,
    ) -> Self {
        Self {
            context,
            participants,
            current_path,
            id,
            profiles,
            docs: workspace_has_agentdesk_docs_with(current_path, |path| {
                std::path::Path::new(path).exists()
            }),
        }
    }

    pub(super) fn render(&self) -> Option<Rendered> {
        let direct = self.context.kind == ChannelKind::Direct;
        let values = Bindings::default()
            .value("legacy_context", self.context.literal.clone())
            .value("channel_id", Some(self.id.get().to_string()))
            .value("channel.name", self.context.name.clone())
            .value("channel.category", self.context.category.clone())
            .value("current_path", Some(self.current_path.to_owned()))
            .value("provider", self.context.provider.clone())
            .value(
                "profile",
                Some(prompt_manifest_profile(self.profiles.dispatch).to_owned()),
            )
            .flag("dm", direct)
            .flag("thread", self.context.kind == ChannelKind::Thread)
            .flag(
                "headless",
                self.profiles.shared == SharedPromptProfile::Headless,
            )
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
