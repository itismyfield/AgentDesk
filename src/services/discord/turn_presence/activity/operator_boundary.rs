//! An operator close may retire only the open transcript it observed before releasing its lease.
use super::*;
use crate::services::tui_o::shadow::{SourceId, capture::Fingerprint};
use crate::services::tui_o::writer::input_facts::ChannelFact;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Boundary {
    key: Key,
    source: SourceId,
    stamp: Fingerprint,
}

impl Boundary {
    pub(super) fn current(&self) -> bool {
        Fingerprint::path(&self.source).is_ok_and(|stamp| stamp == self.stamp)
    }
}

pub struct Captured {
    watch: Arc<Mutex<Watch>>,
    generation: u64,
    revision: u64,
    boundary: Boundary,
}

pub fn capture(channel: ChannelId, session: &str) -> Option<Captured> {
    let watch = lock(&WATCHES).get(&channel.get())?.clone();
    let view = lock(&watch);
    let key = view
        .key
        .as_ref()
        .filter(|key| key.session == session)?
        .clone();
    let facts = match &view.outcome {
        Outcome::Source { facts, .. } => facts.as_ref(),
        Outcome::Tail(reader) => &reader.facts,
        _ => return None,
    };
    facts.open_window()?;
    let source = facts.binding().source.clone();
    let stamp = Fingerprint::path(&source)
        .ok()
        .filter(|stamp| stamp.len == view.through)?;
    Some(Captured {
        watch: watch.clone(),
        generation: view.generation,
        revision: view.revision,
        boundary: Boundary { key, source, stamp },
    })
}

impl Captured {
    pub fn commit(self) {
        let mut view = lock(&self.watch);
        if (view.generation, view.revision) == (self.generation, self.revision)
            && view.key.as_ref() == Some(&self.boundary.key)
            && self.boundary.current()
        {
            view.released = Some(self.boundary);
            view.revision += 1;
        }
    }
}

pub(super) fn released(view: &Watch, fact: &ChannelFact) -> Option<Boundary> {
    let boundary = view.released.as_ref()?;
    (matches!(fact.state, TurnState::Open { .. })
        && view.key.as_ref() == Some(&boundary.key)
        && fact.binding.source == boundary.source
        && fact.through == boundary.stamp.len
        && boundary.current())
    .then(|| boundary.clone())
}

pub(super) fn observe(
    watch: &Mutex<Watch>,
    guard: MutexGuard<'_, Watch>,
    key: &Key,
    strict: bool,
    ports: &dyn Ports,
    boundary: Boundary,
) -> Answer {
    let mut answer = ask_pane(watch, guard, key, strict, || {
        if key.provider == ShadowProvider::Claude
            && ports.final_ready(&key.session)
            && boundary.current()
        {
            observed(Activity::Idle, "operator_released")
        } else {
            observed(Activity::Unknown, "operator_released")
        }
    });
    if let Some(stamp) = &mut answer.1 {
        stamp.released = Some(boundary);
    }
    answer
}
