use std::time::SystemTime;

use tokio::time::Instant;

use super::{Taken, Takeover};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::writer::host::{FencedFacts, HostIo};
use crate::services::tui_o::writer::{activation, adoption, deferred};

#[derive(Clone, PartialEq, Eq)]
struct Progress {
    source: SourceId,
    len: u64,
    modified: Option<SystemTime>,
    sends: (u64, u64),
}

#[derive(Default)]
pub(super) struct Stall {
    seen: Option<(Progress, Instant)>,
}

impl Stall {
    pub(super) fn expired<I: HostIo>(&mut self, takeover: &Takeover<'_, I>) -> Option<SourceId> {
        let Some(now) = progress(takeover) else {
            self.seen = None;
            return None;
        };
        match &self.seen {
            Some((seen, since)) if *seen == now => {
                (since.elapsed() >= deferred::STALLED).then_some(now.source)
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
    let meta = std::fs::metadata(&source.path).ok()?;
    let sends = {
        let _adoption = takeover.candidate.lock();
        takeover.candidate.sends()
    };
    Some(Progress {
        len: meta.len(),
        modified: meta.modified().ok(),
        source,
        sends,
    })
}

pub(super) async fn take<I: HostIo>(
    takeover: &Takeover<'_, I>,
    source: SourceId,
) -> Result<(), Taken> {
    let Takeover {
        io,
        channel,
        provider,
        candidate,
        gate,
        store,
        ..
    } = *takeover;
    let pinned = adoption::at_end(&source).map_err(Taken::Retry)?;
    let sends = {
        let _adoption = candidate.lock();
        candidate.sends()
    };
    if activation::body_in_flight(sends) {
        return Err(Taken::Retry("Legacy body send in flight".into()));
    }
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
        let sources = || {
            let events = takeover
                .events()
                .map_err(|taken| taken.detail().to_owned())?;
            let current = adoption::current(&events).map(|(current, _)| current);
            if current.as_ref() != Some(&source) || candidate.sends() != sends {
                return Err("Legacy moved before O took the rollout".to_owned());
            }
            let now = adoption::at_end(&source)?;
            let grew = || "the rollout grew before O took it".to_owned();
            (now == pinned).then(|| vec![now]).ok_or_else(grew)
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
        result.flatten().ok_or_else(changed)?.map_err(Taken::Retry)
    })();
    if let Err(error) = hold.release().await {
        tracing::warn!(channel, %error, "[tui_o] intake fence rollback failed");
    }
    taken
}
