use tokio::time::Instant;

use super::{Taken, Takeover};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::host::{FencedFacts, HostIo};
use crate::services::tui_o::writer::{activation, adoption, deferred};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Progress {
    source: SourceId,
    version: adoption::ReadVersion,
    sends: (u64, u64),
}

#[derive(Default)]
pub(super) struct Stall {
    seen: Option<(Progress, Instant)>,
}

impl Stall {
    pub(super) fn expired<I: HostIo>(&mut self, takeover: &Takeover<'_, I>) -> Option<Progress> {
        let Some(now) = progress(takeover) else {
            self.seen = None;
            return None;
        };
        match &self.seen {
            Some((seen, since)) if *seen == now => {
                (since.elapsed() >= deferred::STALLED).then_some(now)
            }
            _ => {
                self.seen = Some((now, Instant::now()));
                None
            }
        }
    }
}

fn progress<I: HostIo>(takeover: &Takeover<'_, I>) -> Option<Progress> {
    let events = takeover.events().ok()?;
    let (source, _) = adoption::current(&events)?;
    let version = adoption::ReadVersion::of(&source.path)?;
    let _adoption = takeover.candidate.lock();
    Some(Progress {
        version,
        source,
        sends: takeover.candidate.sends(),
    })
}

pub(super) async fn take<I: HostIo>(
    takeover: &Takeover<'_, I>,
    progress: Progress,
) -> Result<(), Taken> {
    let (io, channel, provider) = (takeover.io, takeover.channel, takeover.provider);
    let (candidate, gate, store) = (takeover.candidate, takeover.gate, takeover.store);
    if activation::body_in_flight(progress.sends) {
        return Err(Taken::Retry("Legacy body send in flight".into()));
    }
    let source = progress.source.clone();
    let pin = tokio::task::spawn_blocking(move || adoption::at_end(&source, &progress.version));
    let pinned = pin
        .await
        .map_err(|error| Taken::Retry(error.to_string()))?
        .map_err(Taken::Retry)?;
    let changed = || Taken::Retry("gateway ownership changed before O activation".into());
    let expected = gate.current().epoch().ok_or_else(changed)?;
    let FencedFacts {
        hold,
        facts,
        queued_bodies,
    } = io
        .intake_fence(channel, provider)
        .await
        .map_err(Taken::Retry)?;
    let taken = (|| {
        if let Some(detail) = facts.final_blocker() {
            return Err(Taken::Final(detail));
        }
        if queued_bodies != 0 {
            let detail = format!("{queued_bodies} queued Legacy bodies");
            return Err(Taken::Retry(detail));
        }
        let mut failure = None;
        let sources = || {
            let events = takeover.events().map_err(|taken| {
                let detail = taken.detail().to_owned();
                failure = Some(taken);
                detail
            })?;
            let current = adoption::current(&events).map(|(current, _)| current);
            if current != Some(progress.source) || candidate.sends() != progress.sends {
                return Err("Legacy moved before O took the rollout".to_owned());
            }
            pinned.unchanged()?;
            Ok(vec![pinned.init()])
        };
        let local = || {
            let custody = io.local_custody(channel, provider)?;
            Ok(custody.blocks_takeover() || io.relaying(channel))
        };
        let result = gate.admit(|epoch| {
            (epoch == expected).then(|| {
                activation::activate_with(store, channel, Ok(facts), local, candidate, sources)
            })
        });
        result
            .flatten()
            .ok_or_else(changed)?
            .map_err(|detail| failure.unwrap_or(Taken::Retry(detail)))
    })();
    if let Err(error) = hold.release().await {
        tracing::warn!(channel, %error, "[tui_o] intake fence rollback failed");
    }
    taken
}
