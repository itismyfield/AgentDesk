#[cfg(any(test, feature = "test-support"))]
use super::session_stop::TestBindingRoot;
use super::{Arc, ChannelId, CommandStop, ProviderKind, SharedData, StopTarget};
use super::{claude_stop_identity::owned_input_rows, source_incarnation::SourceIncarnation};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog};
use crate::services::tui_o::writer::input_facts::{InputFacts, Ordered, TurnState};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek};

#[derive(Clone, PartialEq, Eq)]
struct Observed {
    session: String,
    binding: SourceBinding,
    opener: (u64, u64),
    opener_hash: [u8; 32],
}

pub(super) async fn interrupt(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    reason: &str,
    provider: &ProviderKind,
    shadow: ShadowProvider,
) -> CommandStop {
    #[cfg(any(test, feature = "test-support"))]
    let binding_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
    #[cfg(any(test, feature = "test-support"))]
    let root_read = binding_root.clone();
    let shared_read = shared.clone();
    let kind = provider.clone();
    let observed = tokio::task::spawn_blocking(move || {
        #[cfg(any(test, feature = "test-support"))]
        let _root = TestBindingRoot::enter(root_read.as_deref());
        observe(&shared_read, channel, &kind, shadow)
    })
    .await;
    let (expected, owns, clean) = match observed.map_err(|e| e.to_string()).and_then(|o| o) {
        Ok(Some(observed)) => observed,
        Ok(None) => return CommandStop::NoActiveTurn,
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "owned input stop could not observe its evidence");
            return CommandStop::Observed(false);
        }
    };
    if !owns {
        return CommandStop::NoActiveTurn;
    }
    if !clean {
        return CommandStop::Observed(false);
    }
    let target = StopTarget::for_session(&expected.session);
    if matches!(target, StopTarget::Refused { .. }) {
        return CommandStop::Observed(false);
    }
    let source = expected.binding.clone();
    let incarnation = SourceIncarnation::capture(&expected.session);
    let shared = shared.clone();
    let kind = provider.clone();
    let open = Arc::new(move || {
        #[cfg(any(test, feature = "test-support"))]
        let _root = TestBindingRoot::enter(binding_root.as_deref());
        incarnation.matches(&expected.session)
            && observe(&shared, channel, &kind, shadow)
                .ok()
                .flatten()
                .is_some_and(|(now, owns, clean)| now == expected && owns && clean)
    });
    let outcome =
        super::interrupt_observed_session_on(&target, provider, reason, open, Some(source)).await;
    CommandStop::Observed(outcome.sent_keys)
}

fn session(
    shared: &SharedData,
    channel: ChannelId,
    provider: &ProviderKind,
) -> Result<Option<String>, String> {
    let owners = shared.tmux_watchers.authoritative_session_bindings(channel);
    match owners.as_slice() {
        [owner] => return Ok(Some(owner.tmux_session_name.clone())),
        [] => {}
        _ => return Err("ambiguous session owner".into()),
    }
    let core = shared.core.try_lock().map_err(|e| e.to_string())?;
    Ok(core
        .sessions
        .get(&channel)
        .and_then(|session| session.channel_name.as_ref())
        .map(|name| provider.build_tmux_session_name(name)))
}

fn observe(
    shared: &SharedData,
    channel: ChannelId,
    provider: &ProviderKind,
    shadow: ShadowProvider,
) -> Result<Option<(Observed, bool, bool)>, String> {
    let Some(session) = session(shared, channel, provider)? else {
        return Ok(None);
    };
    let binding = source(
        channel,
        &session,
        shadow,
        crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str())
            .ok_or("missing provider")?,
    )?;
    if let ShadowProvider::Codex = shadow {
        let path = &binding.source.path;
        #[cfg(unix)]
        let turn = super::codex_stop_verdict::legacy_open_turn(&session, path)?;
        #[cfg(not(unix))]
        let turn = crate::services::codex_tui::busy_inject::read_latest_turn(path)
            .filter(|read| read.end == crate::services::codex_tui::busy_inject::NativeEnd::Open)
            .and_then(|read| read.turn);
        let Some(turn) = turn else {
            return Ok(None);
        };
        let owns = crate::services::tui_input::human_frame::history::codex_received_in(
            &session,
            &binding.source.session_id,
            path,
            &turn,
        )?;
        return Ok(Some((
            Observed {
                session,
                binding,
                opener: (0, 0),
                opener_hash: Sha256::digest(turn.as_bytes()).into(),
            },
            owns,
            true,
        )));
    }
    let mut file = std::fs::File::open(&binding.source.path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
    let mut facts = InputFacts::open(binding.clone())?;
    let (mut through, mut opener) = (0, None);
    let fact = loop {
        let fact = facts.poll(crate::services::tui_o::shadow::MAX_READ_BYTES)?;
        for event in facts.events() {
            match event {
                Ordered::Opened { range, .. } => opener = Some(*range),
                Ordered::Closed { .. } => opener = None,
                Ordered::Input { .. } => {}
            }
        }
        if fact.through == facts.source_len()? {
            break fact;
        }
        if fact.through <= through {
            return Err("incomplete transcript evidence".into());
        }
        through = fact.through;
    };
    match fact.state {
        TurnState::Idle => return Ok(None),
        TurnState::Unknown => return Err("turn state unobserved".into()),
        TurnState::Open { .. } => {}
    }
    let opener = opener.ok_or("open turn has no observed opener")?;
    file.seek(std::io::SeekFrom::Start(opener.0))
        .map_err(|e| e.to_string())?;
    let mut row = vec![0; usize::try_from(opener.1 - opener.0).map_err(|e| e.to_string())?];
    file.read_exact(&mut row).map_err(|e| e.to_string())?;
    let record: serde_json::Value = serde_json::from_slice(&row).map_err(|e| e.to_string())?;
    if record
        .get("sessionId")
        .is_some_and(|id| id.as_str() != Some(binding.source.session_id.as_str()))
    {
        return Err("opener names another native session".into());
    }
    let (owns, clean) = owned_input_rows(
        &binding.source.path,
        (dev, ino),
        &session,
        &binding.source.session_id,
        opener.1,
        fact.through,
    )?;
    Ok(Some((
        Observed {
            session,
            binding,
            opener,
            opener_hash: Sha256::digest(row).into(),
        },
        owns,
        clean,
    )))
}

fn source(
    channel: ChannelId,
    session: &str,
    shadow: ShadowProvider,
    kind: RuntimeHandoffKind,
) -> Result<SourceBinding, String> {
    let runtime = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session);
    let events =
        ChannelBindingLog::new(channel.get(), shadow).binding_events_since(channel.get(), 0)?;
    let logged = !events.is_empty();
    let events: Vec<_> = events
        .into_iter()
        .filter(|event| event.tmux_session == session)
        .collect();
    if logged && events.is_empty() {
        return Err("source log names another session".into());
    }
    if !events.is_empty() {
        let (sources, _) = crate::services::tui_o::writer::adoption::logged(&events)
            .map_err(|error| format!("unresolved source binding: {error:?}"))?;
        let source = sources
            .last()
            .cloned()
            .cloned()
            .ok_or("no source is bound")?;
        if runtime.as_ref().is_some_and(|binding| {
            binding.runtime_kind != kind
                || std::path::Path::new(&binding.output_path) != source.path
                || binding.session_id.as_deref() != Some(source.session_id.as_str())
        }) {
            return Err("live and durable source bindings disagree".into());
        }
        return Ok(SourceBinding {
            channel_id: channel.get(),
            provider: shadow,
            source,
        });
    }
    let binding = runtime.ok_or("transcript binding unavailable")?;
    if binding.runtime_kind != kind {
        return Err("owned input stop requires a TUI source".into());
    }
    let native_session = binding
        .session_id
        .filter(|id| !id.is_empty())
        .ok_or("native session identity unavailable")?;
    let file = std::fs::File::open(&binding.output_path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
    Ok(SourceBinding {
        channel_id: channel.get(),
        provider: shadow,
        source: SourceId {
            session_id: native_session,
            path: binding.output_path.into(),
            dev,
            ino,
        },
    })
}
