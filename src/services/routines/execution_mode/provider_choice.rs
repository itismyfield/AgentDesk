use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunAiMode {
    Channel,
    Fixed,
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAi {
    pub mode: RunAiMode,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct ProviderChoice {
    pub provider: Option<String>,
    pub model: Option<String>,
}

impl ProviderChoice {
    pub const AUTO: &str = "auto";

    pub fn is_auto(&self) -> bool {
        self.provider.as_deref() == Some(Self::AUTO)
    }

    pub fn fixed_provider(&self) -> Option<&str> {
        self.provider.as_deref().filter(|_| !self.is_auto())
    }

    pub fn fixed_model(&self) -> Option<&str> {
        self.model.as_deref().filter(|_| !self.is_auto())
    }

    pub fn difficulty(&self) -> Option<&str> {
        self.model.as_deref().filter(|_| self.is_auto())
    }
}
