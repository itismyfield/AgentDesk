use super::{
    Feature, ProviderCapabilities, ProviderCompactionAdapter, ProviderDefaultBehavior,
    ProviderDescriptor, ProviderExecutionAdapter, ProviderInput, ProviderKind,
    ProviderReadinessAdapter, SessionFeatures, derived_counterpart_ids, provider_catalog,
};
use crate::domain::{runtime_handoff::RuntimeHandoffKind, unit_identity::ShadowProvider};

impl ShadowProvider {
    pub fn provider(self) -> &'static ProviderKind {
        match self {
            Self::Claude => &ProviderKind::Claude,
            Self::Codex => &ProviderKind::Codex,
        }
    }
}

impl RuntimeHandoffKind {
    pub fn shadow_provider(self) -> Option<ShadowProvider> {
        match self {
            Self::ClaudeTui => Some(ShadowProvider::Claude),
            Self::CodexTui => Some(ShadowProvider::Codex),
            Self::LegacyTmuxWrapper => None,
        }
    }

    pub fn provider(self) -> Option<&'static ProviderKind> {
        self.shadow_provider().map(ShadowProvider::provider)
    }
}

impl ProviderKind {
    fn catalog_entry(&self) -> Option<&'static ProviderDescriptor> {
        if !self.is_supported() {
            return None;
        }
        provider_catalog()
            .iter()
            .find(|entry| entry.id == self.as_str())
    }

    pub fn display_name(&self) -> &str {
        self.catalog_entry()
            .map(|entry| entry.display_name)
            .unwrap_or_else(|| self.as_str())
    }

    pub fn preferred_counterparts(&self) -> Vec<Self> {
        if self.catalog_entry().is_none() {
            return Vec::new();
        }
        derived_counterpart_ids(self.as_str())
            .into_iter()
            .filter_map(Self::from_str)
            .collect()
    }

    pub fn counterpart(&self) -> Self {
        self.preferred_counterparts()
            .into_iter()
            .next()
            .unwrap_or_else(|| self.clone())
    }

    pub fn capabilities(&self) -> Option<ProviderCapabilities> {
        self.catalog_entry().map(|entry| entry.capabilities)
    }

    pub fn descriptor(&self) -> Feature<&'static ProviderDescriptor> {
        self.catalog_entry().ok_or("등록되지 않은 AI 채널이에요.")
    }

    pub fn require(&self, input: ProviderInput) -> Feature<()> {
        self.descriptor()?.require(input)
    }

    pub fn supports_resume(&self) -> bool {
        self.require(ProviderInput::Resume).is_ok()
    }

    pub fn execution_adapter(&self) -> Option<ProviderExecutionAdapter> {
        self.catalog_entry().map(|entry| entry.execution_adapter)
    }

    pub fn session_feature<T>(&self, select: fn(&SessionFeatures) -> Feature<T>) -> Feature<T> {
        select(&self.descriptor()?.session_features)
    }

    pub fn compaction_adapter(&self) -> Option<ProviderCompactionAdapter> {
        self.session_feature(|f| f.compact).ok()
    }

    pub fn readiness_adapter(&self) -> Option<ProviderReadinessAdapter> {
        self.catalog_entry().map(|entry| entry.readiness_adapter)
    }

    pub fn default_model_behavior(&self) -> ProviderDefaultBehavior {
        self.catalog_entry()
            .map(|entry| entry.default_behavior)
            .unwrap_or(ProviderDefaultBehavior {
                resume_without_reset: true,
                runtime_model: None,
            })
    }

    pub fn from_str(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase();
        provider_catalog()
            .iter()
            .find(|entry| entry.matches_id_or_alias(&normalized))
            .and_then(ProviderDescriptor::kind)
    }

    pub fn canonical_short_name(raw: &str) -> Option<&'static str> {
        let entry = Self::from_str(raw)?.descriptor().ok()?;
        (entry.id == raw).then_some(entry.short_name)
    }

    pub fn from_str_or_retired(raw: &str) -> Option<Self> {
        Self::from_str(raw)
            .or_else(|| super::retired_provider_id(raw).map(|id| Self::Unsupported(id.to_string())))
    }

    pub fn from_str_or_unsupported(raw: &str) -> Self {
        Self::from_str(raw).unwrap_or_else(|| Self::Unsupported(raw.trim().to_string()))
    }

    pub fn default_context_window(&self) -> Option<u64> {
        self.catalog_entry()
            .filter(|entry| entry.context_window_known && entry.default_context_window > 0)
            .map(|entry| entry.default_context_window)
    }

    pub fn compact_cli_config(&self, percent: u64, context_window: u64) -> Vec<(String, String)> {
        if self.compaction_adapter() != Some(ProviderCompactionAdapter::CodexCli) {
            return Vec::new();
        }
        let token_limit = context_window * percent / 100;
        vec![(
            "model_auto_compact_token_limit".to_string(),
            token_limit.to_string(),
        )]
    }

    pub fn terminal_kind(&self) -> Option<RuntimeHandoffKind> {
        match self {
            Self::Claude => Some(RuntimeHandoffKind::ClaudeTui),
            Self::Codex => Some(RuntimeHandoffKind::CodexTui),
            Self::Antigravity | Self::Unsupported(_) => None,
        }
    }

    pub fn stream_only(&self) -> bool {
        self.is_supported() && Self::stream_only_canonical_id(self.as_str())
    }

    pub fn stream_only_canonical_id(id: &str) -> bool {
        provider_catalog()
            .iter()
            .any(|entry| entry.id == id && !entry.supports_tui_hosting)
    }

    pub fn supports_tui_hosting_canonical_id(id: &str) -> bool {
        provider_catalog()
            .iter()
            .any(|entry| entry.id == id && entry.supports_tui_hosting)
    }

    pub fn supports_tui_hosting(&self) -> bool {
        self.catalog_entry()
            .is_some_and(|entry| entry.supports_tui_hosting)
    }
}
