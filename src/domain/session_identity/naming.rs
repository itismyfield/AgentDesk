use super::SessionIdentity;
use crate::domain::provider::naming::tmux_session_prefix;
use crate::domain::provider::{ProviderKind, provider_catalog, retired_provider_ids};

pub fn parse_provider_and_channel_from_tmux_name(
    session_name: &str,
) -> Option<(ProviderKind, String)> {
    let prefix = format!("{}-", tmux_session_prefix());
    let stripped = session_name.strip_prefix(&prefix)?;
    for entry in provider_catalog() {
        let prefix = format!("{}-", entry.id);
        if let Some(rest) = stripped.strip_prefix(&prefix)
            && let Some(provider) = ProviderKind::from_str(entry.id)
        {
            return Some((provider, rest.to_string()));
        }
    }
    for id in retired_provider_ids() {
        if let Some(rest) = stripped.strip_prefix(&format!("{id}-")) {
            return Some((ProviderKind::Unsupported(id.to_string()), rest.to_string()));
        }
    }
    provider_catalog()
        .iter()
        .find(|entry| entry.default_channel_provider)
        .and_then(|entry| entry.kind())
        .map(|provider| (provider, stripped.to_string()))
}

pub fn recorded_provider(stored: Option<&str>, session_key: Option<&str>) -> Option<ProviderKind> {
    if let Some(stored) = stored.map(str::trim).filter(|value| !value.is_empty()) {
        return ProviderKind::from_str_or_retired(stored);
    }
    let identity = SessionIdentity::parse(session_key?)?;
    match identity.provider_from_key.as_deref() {
        Some(named) => ProviderKind::from_str_or_retired(named),
        None => identity
            .provider_and_channel()
            .map(|(provider, _)| provider),
    }
}

impl SessionIdentity {
    #[cfg(any(test, feature = "test-support"))]
    pub fn records_provider(&self, provider: &ProviderKind) -> bool {
        let keyed = self
            .provider_from_key
            .as_deref()
            .map(ProviderKind::from_str_or_retired);
        let named = self.provider_and_channel().map(|(named, _)| named);
        (keyed.is_some() || named.is_some())
            && keyed.is_none_or(|keyed| keyed.as_ref() == Some(provider))
            && named.is_none_or(|named| &named == provider)
    }

    pub fn provider_and_channel(&self) -> Option<(ProviderKind, String)> {
        parse_provider_and_channel_from_tmux_name(&self.tmux_name)
    }
}
