use crate::domain::ids::ChannelId;

use super::runtime_guide::{Bindings, Rendered, render_section};
use crate::domain::provider::{ProviderKind, descriptor_by_canonical_id};
use crate::services::channel_roles::config_projection::{
    channel_has_agent_binding, known_thread_parent,
};
use crate::services::chat::response_sanitizer::PromptSection;
use crate::services::session_host::surface_policy::{Relation, relation, uses_relay};
use crate::services::session_host::thread_host::{PolicyHost, parent_policy_for};

pub struct ChannelContext {
    direct: bool,
    pub(super) name: Option<String>,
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

fn question_forms(provider: Option<&str>, channel: ChannelId) -> bool {
    let Some(entry) = provider.and_then(descriptor_by_canonical_id) else {
        return false;
    };
    let Some(kind) = entry.kind() else {
        return false;
    };
    let bound = match relation(channel.get()) {
        Relation::Child { parent } => ChannelId::new(parent),
        _ => channel,
    };
    cfg!(unix)
        && entry.choice_prompt.supports_question_forms
        && uses_relay(&kind, channel.get())
        && channel_has_agent_binding(bound, None)
}

fn session_choices(provider: Option<&str>, channel: ChannelId) -> bool {
    let Some(entry) = provider.and_then(descriptor_by_canonical_id) else {
        return false;
    };
    if !entry.choice_prompt.supports_hosted_session_choices {
        return false;
    }
    let PolicyHost::Hosted {
        endpoint,
        via_parent,
    } = parent_policy_for(channel.get(), entry.id)
    else {
        return false;
    };
    crate::services::session_host::registry::reports_choice_windows(endpoint.host)
        && channel_has_agent_binding(via_parent.map_or(channel, ChannelId::new), None)
}

impl ChannelContext {
    pub(super) fn from_base<'a>(
        base: &'a str,
        provider: &ProviderKind,
    ) -> (Self, Option<String>, &'a str) {
        let field = |key: &str| base.lines().find_map(|line| line.strip_prefix(key));
        let context = field("Discord context: ").unwrap_or_default();
        let name = context
            .strip_prefix("channel #")
            .and_then(|s| s.split_once(" (ID: "))
            .map(|(n, _)| n);
        let category = context.split_once(") (category: ").and_then(|(_, s)| {
            s.split_once("), a thread of main channel ")
                .map(|(category, _)| category)
                .or_else(|| s.strip_suffix(')'))
        });
        let channel = Self::new(name, category, provider, context == "DM");
        let requester = base.lines().find_map(|line| {
            Some(
                line.strip_prefix("- ")?
                    .strip_suffix(" [DM requester]")?
                    .to_owned(),
            )
        });
        let path = field("Current working directory: ").unwrap_or_default();
        (channel, requester, path)
    }

    pub(super) fn render(
        self,
        id: ChannelId,
        requester: Option<String>,
        current_path: &str,
        profile: &str,
        docs: bool,
    ) -> Option<Rendered> {
        let direct = self.direct;
        let requester = requester.filter(|_| direct);
        let choices = !direct && session_choices(self.provider.as_deref(), id);
        let forms = !direct && question_forms(self.provider.as_deref(), id);
        let values = Bindings::default()
            .value("legacy_context", self.literal)
            .value("channel_id", Some(id.get().to_string()))
            .value("channel.name", self.name)
            .value("channel.category", self.category)
            .value(
                "channel.parent_id",
                known_thread_parent(id).map(|parent| parent.to_string()),
            )
            .value("current_path", Some(current_path.to_owned()))
            .value("provider", self.provider)
            .value("profile", Some(profile.to_owned()))
            .flag("channel.session_choices", choices)
            .flag("channel.question_forms", forms)
            .flag("dm", direct)
            .value("dm.requester", requester.clone())
            .flag("workspace.docs", docs)
            .rows(
                "participants",
                ["participant.label", "participant.requester"],
                requester
                    .into_iter()
                    .map(|label| [Some(label), Some("true".into())]),
            );
        render_section(PromptSection::Base, &values)
    }
}
