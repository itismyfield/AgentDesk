//! Serializable epoch evidence is separate from a live observation that admits writes.
pub use crate::domain::session_identity::PaneEpoch;

#[cfg(unix)]
pub(crate) struct LiveEpoch(PaneEpoch);

#[cfg(unix)]
impl LiveEpoch {
    pub(crate) fn observe(
        provider: &str,
        target: &serde_json::Value,
        pin: &crate::services::tui_input::submission_tmux::guarded::PaneIdentity,
    ) -> Result<Self, String> {
        let context = Self::authority(provider, target)?;
        Ok(Self(PaneEpoch {
            host: "tmux".into(),
            endpoint: context.host.ok_or("unknown host")?,
            owner: context.tmux_session,
            root: context.owner_runtime_root,
            execution_nonce: context.execution_nonce,
            physical: pin.epoch_fields(),
        }))
    }

    pub(crate) fn authority(
        provider: &str,
        target: &serde_json::Value,
    ) -> Result<crate::services::tui_prompt_dedupe::binding_context::BindingContext, String> {
        use crate::services::tui_prompt_dedupe::binding_context::{self, SpawnNonceMarker};
        let owner = target["owner"].as_str().ok_or("missing owner")?;
        let SpawnNonceMarker::Known(nonce) = binding_context::observe_spawn_nonce_marker(owner)
        else {
            return Err("unknown spawn nonce".into());
        };
        let context = binding_context::execution_context(provider, &nonce)?;
        if target["execution_nonce"] != nonce
            || target["root"] != context.owner_runtime_root
            || target["host"] != "tmux"
            || context.tmux_session != owner
            || context.host.is_none()
        {
            return Err("epoch authority mismatch".into());
        }
        Ok(context)
    }
    pub(crate) fn record(&self) -> PaneEpoch {
        self.0.clone()
    }
    pub(crate) fn condition(&self, session: &str, previous: &str) -> Result<String, String> {
        use crate::services::tui_prompt_dedupe::binding_context::{
            SpawnNonceMarker, observe_spawn_nonce_marker,
        };
        if session != self.0.owner
            || observe_spawn_nonce_marker(session)
                != SpawnNonceMarker::Known(self.0.execution_nonce.clone())
        {
            return Err("epoch changed".into());
        }
        Ok(tmux_condition(&self.0.physical, previous))
    }
}

#[cfg(unix)]
pub(crate) fn tmux_condition(physical: &[String; 5], previous: &str) -> String {
    ["pid", "session_id", "window_id", "pane_id", "pane_pid"]
        .iter()
        .zip(physical)
        .fold(previous.to_owned(), |condition, (name, value)| {
            format!("#{{&&:{condition},#{{==:#{{{name}}},{value}}}}}")
        })
}
