use serde_json::json;

use crate::db::agents::AgentChannelBindings;
use crate::dispatch::dispatch_channel::provider_from_channel_suffix;
use crate::services::provider::ProviderKind;

use super::json_map_string_field;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewCounterModelProviderResolution {
    pub source_provider: ProviderKind,
    pub target_provider: ProviderKind,
    pub reason: String,
}

fn review_context_provider(
    context: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<ProviderKind> {
    json_map_string_field(context, key).and_then(ProviderKind::from_str)
}

fn review_main_provider(bindings: &AgentChannelBindings) -> Option<(ProviderKind, &'static str)> {
    bindings
        .provider
        .as_deref()
        .and_then(ProviderKind::from_str)
        .map(|provider| (provider, "agent_main_provider"))
        .or_else(|| {
            bindings
                .resolved_primary_provider_kind()
                .map(|provider| (provider, "agent_current_provider"))
        })
        .or_else(|| {
            bindings
                .primary_channel()
                .as_deref()
                .and_then(provider_from_channel_suffix)
                .and_then(ProviderKind::from_str)
                .map(|provider| (provider, "agent_primary_channel_suffix"))
        })
}

pub(crate) fn resolve_review_counter_model_provider(
    bindings: &AgentChannelBindings,
    context: &serde_json::Map<String, serde_json::Value>,
) -> Option<ReviewCounterModelProviderResolution> {
    let (source_provider, source_reason) =
        if let Some(provider) = review_context_provider(context, "implementer_provider") {
            (provider, "explicit_implementer_provider")
        } else if let Some(provider) = review_context_provider(context, "from_provider") {
            (provider, "explicit_from_provider")
        } else {
            review_main_provider(bindings)?
        };

    let target_provider = source_provider.counterpart();
    let reason = format!(
        "{}:{}=>{}",
        source_reason,
        source_provider.as_str(),
        target_provider.as_str()
    );

    Some(ReviewCounterModelProviderResolution {
        source_provider,
        target_provider,
        reason,
    })
}

pub(super) fn apply_review_counter_model_provider_context(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    bindings: &AgentChannelBindings,
) {
    let Some(resolution) = resolve_review_counter_model_provider(bindings, obj) else {
        return;
    };

    obj.insert(
        "from_provider".to_string(),
        json!(resolution.source_provider.as_str()),
    );
    obj.insert(
        "target_provider".to_string(),
        json!(resolution.target_provider.as_str()),
    );
    obj.insert(
        "counter_model_resolution_reason".to_string(),
        json!(resolution.reason),
    );
}
