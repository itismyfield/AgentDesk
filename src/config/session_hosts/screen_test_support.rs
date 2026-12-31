use super::boot::HOSTING;
use crate::config::Config;
use crate::config::runtime_settings::{HostingRequest, effective_tui_request};
use std::sync::PoisonError;

#[must_use]
pub struct Screen(Vec<(String, u64, Option<HostingRequest>)>);

impl Screen {
    pub fn new(bindings: impl IntoIterator<Item = (u64, &'static str)>) -> Self {
        let config = Config::default();
        let mut hosting = HOSTING.write().unwrap_or_else(PoisonError::into_inner);
        let mut previous = Vec::new();
        for (channel, provider) in bindings {
            let request = effective_tui_request(&config, provider, Some(true), None);
            let requests = hosting.requests.entry(provider.to_owned()).or_default();
            previous.push((
                provider.to_owned(),
                channel,
                requests.insert(Some(channel), request),
            ));
        }
        Self(previous)
    }

    pub fn both(channel: u64) -> Self {
        Self::new([(channel, "claude"), (channel, "codex")])
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let mut hosting = HOSTING.write().unwrap_or_else(PoisonError::into_inner);
        for (provider, channel, old) in self.0.drain(..).rev() {
            let requests = hosting.requests.entry(provider).or_default();
            if let Some(old) = old {
                requests.insert(Some(channel), old);
            } else {
                requests.remove(&Some(channel));
            }
        }
    }
}
