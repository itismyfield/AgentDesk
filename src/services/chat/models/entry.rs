use std::borrow::Cow;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelCatalogEntry {
    pub value: Cow<'static, str>,
    pub label: Cow<'static, str>,
    pub description: Cow<'static, str>,
}

impl ModelCatalogEntry {
    pub(super) fn owned(value: String, label: String, description: String) -> Self {
        Self {
            value: Cow::Owned(value),
            label: Cow::Owned(label),
            description: Cow::Owned(description),
        }
    }
}

pub(super) fn is_safe_model_selector(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed.is_ascii()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
}
