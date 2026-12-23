//! Same-provider account routing. Prefer healthy accounts, but keep session launch
//! possible when none are eligible.
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

use super::{
    DEFAULT_PROFILE_ID, ProviderAuthProfileDef, extra_account_login_supported, intern_provider,
};
use crate::services::provider::ProviderKind;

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
        for id in self.fallback_profile.iter().chain(self.priority.iter()) {
            if id == DEFAULT_PROFILE_ID {
                continue;
            }
            let def = catalog
                .get(id)
                .ok_or_else(|| format!("unknown fallback auth_profile '{id}'"))?;
            if intern_provider(&def.provider).map_err(|e| e.to_string())? != *provider {
                return Err(format!(
                    "fallback auth_profile '{id}' belongs to a different provider"
                ));
            }
        }
        Ok(())
    }

    /// Current, explicit fallback, priority, sorted remainder; global home is opt-in.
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
        if self.include_remaining {
            let remaining: BTreeSet<_> = catalog
                .iter()
                .filter_map(|(id, def)| {
                    (intern_provider(&def.provider).ok().as_ref() == Some(provider)).then_some(id)
                })
                .collect();
            for id in remaining {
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
    fn prune(&mut self, now: i64) {
        self.routes
            .retain(|_, route| now.saturating_sub(route.touched_at) < ROUTE_TTL_SECONDS);
    }

    fn preferred(
        &self,
        provider: &str,
        channel: u64,
        candidates: &[String],
        now: i64,
        available: impl Fn(&str) -> bool,
    ) -> Option<String> {
        self.routes
            .get(&(provider.to_string(), channel))
            .filter(|route| {
                route.candidates == candidates
                    && now.saturating_sub(route.touched_at) < ROUTE_TTL_SECONDS
            })
            .map(|route| &route.selected)
            .filter(|selected| candidates.contains(selected) && available(selected))
            .cloned()
            .or_else(|| candidates.iter().find(|id| available(id)).cloned())
    }

    fn preview_for_launch(
        &self,
        provider: &str,
        channel: u64,
        candidates: &[String],
        now: i64,
        available: impl Fn(&str) -> bool,
    ) -> Option<String> {
        self.preferred(provider, channel, candidates, now, available)
            .or_else(|| candidates.first().cloned())
    }

    fn select(
        &mut self,
        provider: &str,
        channel: u64,
        candidates: &[String],
        now: i64,
        available: impl Fn(&str) -> bool,
    ) -> Option<String> {
        self.prune(now);
        let selected = self.preferred(provider, channel, candidates, now, available);
        let route = self
            .routes
            .entry((provider.to_string(), channel))
            .or_default();
        if route.candidates != candidates {
            *route = Route {
                candidates: candidates.to_vec(),
                ..Route::default()
            };
        }
        let selected = selected?;
        route.selected = selected.clone();
        route.touched_at = now;
        Some(selected)
    }

    fn select_for_launch(
        &mut self,
        provider: &str,
        channel: u64,
        candidates: &[String],
        now: i64,
        available: impl Fn(&str) -> bool,
    ) -> Option<String> {
        if let Some(selected) = self.select(provider, channel, candidates, now, available) {
            return Some(selected);
        }
        // Cached usage must not prevent opening a CLI to use another model or tool.
        let primary = candidates.first()?.clone();
        let route = self.routes.get_mut(&(provider.to_string(), channel))?;
        route.selected = primary.clone();
        route.touched_at = now;
        tracing::info!(provider, channel, profile_id = %primary,
            "no healthy auth profile; allowing session launch with configured primary");
        Some(primary)
    }

}

static ROUTER: OnceLock<Mutex<Router>> = OnceLock::new();

fn router() -> &'static Mutex<Router> {
    ROUTER.get_or_init(|| Mutex::new(Router::default()))
}

pub(crate) fn launch_account(
    provider: &ProviderKind,
    channel: u64,
    candidates: &[String],
    available: impl Fn(&str) -> bool,
    preview: bool,
) -> Option<String> {
    if !preview {
        return select_for_launch(provider, channel, candidates, available);
    }
    let now = chrono::Utc::now().timestamp();
    let snapshot = ROUTER
        .get()
        .map(|router| router.lock().unwrap_or_else(|p| p.into_inner()));
    snapshot
        .as_deref()
        .unwrap_or(&Router::default())
        .preview_for_launch(provider.as_str(), channel, candidates, now, available)
}

pub fn select_for_launch(
    provider: &ProviderKind,
    channel: u64,
    candidates: &[String],
    available: impl Fn(&str) -> bool,
) -> Option<String> {
    let now = chrono::Utc::now().timestamp();
    let mut router = router().lock().unwrap_or_else(|p| p.into_inner());
    router.select_for_launch(provider.as_str(), channel, candidates, now, available)
}

#[cfg(test)]
mod tests;
