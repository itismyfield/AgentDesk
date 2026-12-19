use super::{DiscordHealthSnapshot, HealthStatus};

impl DiscordHealthSnapshot {
    pub fn status(&self) -> HealthStatus {
        self.status
    }

    pub(super) fn require_providers(mut self) -> Self {
        if self.providers.is_empty() {
            self.without_registry = Some((self.status, self.fully_recovered));
            self.status = HealthStatus::Unhealthy;
            self.fully_recovered = false;
            self.degraded_reasons
                .insert(0, "no_providers_registered".into());
        }
        self
    }

    pub(crate) fn provider_status(&self, expected_standby: bool) -> (HealthStatus, bool) {
        self.without_registry
            .filter(|_| expected_standby)
            .unwrap_or((self.status(), self.fully_recovered))
    }
}
