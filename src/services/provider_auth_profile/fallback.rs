use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::{
    DEFAULT_PROFILE_ID, ProviderAuthProfileDef, extra_account_login_supported, intern_provider,
};
use crate::domain::provider::ProviderKind;

pub use crate::domain::provider_auth_profile::FallbackPolicy;

pub trait FallbackPolicyRuntime {
    fn validate(
        &self,
        provider: &ProviderKind,
        catalog: &HashMap<String, ProviderAuthProfileDef>,
    ) -> Result<(), String>;

    fn candidates(
        &self,
        provider: &ProviderKind,
        primary: &str,
        catalog: &HashMap<String, ProviderAuthProfileDef>,
    ) -> Vec<String>;
}

impl FallbackPolicyRuntime for FallbackPolicy {
    fn validate(
        &self,
        provider: &ProviderKind,
        catalog: &HashMap<String, ProviderAuthProfileDef>,
    ) -> Result<(), String> {
        if !(1..=86400).contains(&self.cooldown_secs) {
            return Err("profile fallback cooldown_secs must be between 1 and 86400".into());
        }
        if !extra_account_login_supported(provider) {
            return Err(format!(
                "{} does not support isolated account fallback",
                provider.as_str()
            ));
        }
        let normal = self.fallback_profile.iter().chain(&self.priority);
        for (id, project) in normal
            .map(|id| (id, false))
            .chain(self.project_profiles.iter().map(|id| (id, true)))
        {
            if !project && id == DEFAULT_PROFILE_ID {
                continue;
            }
            let def = catalog
                .get(id)
                .ok_or_else(|| format!("unknown fallback auth_profile '{id}'"))?;
            if project != def.cswap_account.is_some() {
                return Err(format!("cswap profiles must be project-only: '{id}'"));
            }
            if intern_provider(&def.provider).map_err(|e| e.to_string())? != *provider {
                return Err(format!(
                    "fallback auth_profile '{id}' belongs to a different provider"
                ));
            }
        }
        Ok(())
    }

    fn candidates(
        &self,
        provider: &ProviderKind,
        primary: &str,
        catalog: &HashMap<String, ProviderAuthProfileDef>,
    ) -> Vec<String> {
        let mut result = vec![primary.to_string()];
        if !self.enabled || !extra_account_login_supported(provider) {
            return result;
        }
        let mut append = |id: &str| {
            if !result.iter().any(|existing| existing == id) {
                result.push(id.to_string());
            }
        };
        for id in self.fallback_profile.iter().chain(self.priority.iter()) {
            if id == DEFAULT_PROFILE_ID
                || catalog.get(id).is_some_and(|def| {
                    intern_provider(&def.provider).ok().as_ref() == Some(provider)
                })
            {
                append(id);
            }
        }
        result
    }
}

#[derive(Default)]
struct Route {
    candidates: Vec<String>,
    selected: String,
    touched_at: i64,
}

#[derive(Default)]
struct Router {
    routes: HashMap<(String, u64), Route>,
}

const ROUTE_TTL_SECONDS: i64 = 86400;

impl Router {
    fn preferred(
        &self,
        provider: &str,
        channel: u64,
        candidates: &[String],
        now: i64,
        choose: impl FnOnce(Option<&str>) -> Option<String>,
    ) -> Option<String> {
        let prior = self
            .routes
            .get(&(provider.to_string(), channel))
            .filter(|route| {
                route.candidates == candidates
                    && now.saturating_sub(route.touched_at) < ROUTE_TTL_SECONDS
            });
        choose(prior.map(|route| route.selected.as_str()))
    }

    fn launch(
        &mut self,
        provider: &str,
        channel: u64,
        candidates: &[String],
        now: i64,
        preview: bool,
        choose: impl FnOnce(Option<&str>) -> Option<String>,
    ) -> Option<String> {
        let selected = self
            .preferred(provider, channel, candidates, now, choose)
            .or_else(|| candidates.first().cloned())?;
        if !preview {
            self.routes
                .retain(|_, route| now.saturating_sub(route.touched_at) < ROUTE_TTL_SECONDS);
            self.routes.insert(
                (provider.to_owned(), channel),
                Route {
                    candidates: candidates.to_vec(),
                    selected: selected.clone(),
                    touched_at: now,
                },
            );
        }
        Some(selected)
    }
}

static ROUTER: OnceLock<Mutex<Router>> = OnceLock::new();

pub(crate) fn launch_account(
    provider: &ProviderKind,
    channel: u64,
    candidates: &[String],
    choose: impl FnOnce(Option<&str>) -> Option<String>,
    preview: bool,
) -> Option<String> {
    let now = chrono::Utc::now().timestamp();
    let router = ROUTER.get_or_init(|| Mutex::new(Router::default()));
    let mut router = router.lock().unwrap_or_else(|p| p.into_inner());
    router.launch(provider.as_str(), channel, candidates, now, preview, choose)
}

pub fn select_for_launch(
    provider: &ProviderKind,
    channel: u64,
    candidates: &[String],
    available: impl Fn(&str) -> bool,
) -> Option<String> {
    let choose = |prior: Option<&str>| configured(candidates, prior, available);
    launch_account(provider, channel, candidates, choose, false)
}

pub(crate) fn configured(
    candidates: &[String],
    prior: Option<&str>,
    available: impl Fn(&str) -> bool,
) -> Option<String> {
    prior
        .filter(|id| candidates.iter().any(|c| c == id) && available(id))
        .map(str::to_owned)
        .or_else(|| candidates.iter().find(|id| available(id)).cloned())
}

#[cfg(test)]
mod tests;
