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
