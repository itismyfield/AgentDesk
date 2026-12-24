#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct ProviderChoice {
    pub provider: Option<String>,
    pub model: Option<String>,
}
