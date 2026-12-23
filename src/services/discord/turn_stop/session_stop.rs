use super::{
    Arc, ChannelId, CommandStop, ProviderKind, ProviderTurnInterruptOutcome, SharedData, StopTarget,
};
use crate::services::discord::tmux_watcher_registry::AuthoritativeSessionBinding;
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog};
use crate::services::tui_o::writer::input_facts::{InputFacts, TurnState};

#[derive(Clone, PartialEq, Eq)]
struct ObservedTurn {
    session: String,
    binding: SourceBinding,
    native_turn_id: Option<String>,
}

pub struct SessionStop {
    target: StopTarget,
    provider: ProviderKind,
    shared: Arc<SharedData>,
    channel: ChannelId,
    observed: ObservedTurn,
    incarnation: Option<Arc<super::source_incarnation::SourceIncarnation>>,
    #[cfg(any(test, feature = "test-support"))]
    binding_root: Option<std::path::PathBuf>,
}

impl SessionStop {
    pub async fn judge(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> CommandStop {
        #[cfg(any(test, feature = "test-support"))]
        let binding_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
        #[cfg(any(test, feature = "test-support"))]
        let root_read = binding_root.clone();
        let (shared_read, provider_read) = (shared.clone(), provider.clone());
        let observed = tokio::task::spawn_blocking(move || {
            #[cfg(any(test, feature = "test-support"))]
            let _root = TestBindingRoot::enter(root_read.as_deref());
            observe(&shared_read, &provider_read, channel)
        })
        .await;
        let observed = match observed.map_err(|e| e.to_string()).and_then(|o| o) {
            Ok(Some(observed)) => observed,
            Ok(None) => return CommandStop::NoActiveTurn,
            Err(error) => {
                tracing::warn!(channel_id = channel.get(), %error, "session stop could not observe the turn");
                return CommandStop::HostRefused;
            }
        };
        let target = StopTarget::for_session(&observed.session);
        if matches!(target, StopTarget::Refused { .. }) {
            return CommandStop::HostRefused;
        }
        let incarnation = (*provider == ProviderKind::Codex).then(|| {
            Arc::new(super::source_incarnation::SourceIncarnation::capture(
                &observed.session,
            ))
        });
        CommandStop::Session(Self {
            target,
            incarnation,
            provider: provider.clone(),
            shared: shared.clone(),
            channel,
            observed,
            #[cfg(any(test, feature = "test-support"))]
            binding_root,
        })
    }

    pub async fn interrupt(&self, reason: &str) -> ProviderTurnInterruptOutcome {
        let (shared, provider, channel, expected) = (
            self.shared.clone(),
            self.provider.clone(),
            self.channel,
            self.observed.clone(),
        );
        #[cfg(any(test, feature = "test-support"))]
        let binding_root = self.binding_root.clone();
        let incarnation = self.incarnation.clone();
        let open = Arc::new(move || {
            #[cfg(any(test, feature = "test-support"))]
            let _root = TestBindingRoot::enter(binding_root.as_deref());
            incarnation
                .as_ref()
                .is_none_or(|incarnation| incarnation.matches(&expected.session))
                && observe(&shared, &provider, channel).ok().flatten().as_ref() == Some(&expected)
        });
        if self.provider == ProviderKind::Codex {
            super::interrupt_observed_session_on(
                &self.target,
                &self.provider,
                reason,
                open,
                Some(self.observed.binding.clone()),
            )
            .await
        } else {
            super::interrupt_session_on(&self.target, &self.provider, reason, open).await
        }
    }
}

pub(super) fn stop_provider(provider: &ProviderKind) -> Option<ShadowProvider> {
    match provider {
        ProviderKind::Claude => Some(ShadowProvider::Claude),
        ProviderKind::Codex => Some(ShadowProvider::Codex),
        _ => None,
    }
}

fn observe(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<ObservedTurn>, String> {
    let Some(shadow) = stop_provider(provider) else {
        return Ok(None);
    };
    let owners: Vec<AuthoritativeSessionBinding> =
        shared.tmux_watchers.authoritative_session_bindings(channel);
    if owners.is_empty() {
        return Ok(None);
    }
    let events =
        ChannelBindingLog::new(channel.get(), shadow).binding_events_since(channel.get(), 0)?;
    let mut candidates = Vec::new();
    for owner in owners {
        if owner.owner_channel_id != channel {
            continue;
        }
        let session = owner.tmux_session_name;
        let session_events: Vec<_> = events
            .iter()
            .filter(|event| event.tmux_session == session)
            .cloned()
            .collect();
        if session_events.is_empty() {
            continue;
        }
        let (sources, _) = crate::services::tui_o::writer::adoption::logged(&session_events)
            .map_err(|error| format!("unresolved session binding: {error:?}"))?;
        let source = sources
            .last()
            .cloned()
            .cloned()
            .ok_or("no source is bound")?;
        candidates.push((
            session,
            SourceBinding {
                channel_id: channel.get(),
                provider: shadow,
                source,
            },
        ));
    }
    if candidates.len() > 1 {
        return Err("ambiguous authoritative session binding".into());
    }
    let Some((session, binding)) = candidates.pop() else {
        return Ok(None);
    };
    let mut facts = InputFacts::open(binding.clone())?;
    let mut through = 0;
    let fact = loop {
        let fact = facts.poll(crate::services::tui_o::shadow::MAX_READ_BYTES)?;
        let length = std::fs::metadata(&binding.source.path)
            .map_err(|e| e.to_string())?
            .len();
        if fact.through == length {
            break fact;
        }
        if fact.through <= through {
            return Ok(None);
        }
        through = fact.through;
    };
    let TurnState::Open { native_turn_id } = fact.state else {
        return Ok(None);
    };
    #[cfg(unix)]
    if shadow == ShadowProvider::Codex {
        let current = super::codex_stop_verdict::legacy_open_turn(&session, &binding.source.path)?;
        if current.is_none() || current != native_turn_id {
            return Ok(None);
        }
    }
    Ok(Some(ObservedTurn {
        session,
        binding,
        native_turn_id,
    }))
}

#[cfg(any(test, feature = "test-support"))]
#[path = "session_stop_hook_test_support.rs"]
mod session_stop_hook_tests;
#[cfg(any(test, feature = "test-support"))]
pub use session_stop_hook_tests::TestBindingRoot;
