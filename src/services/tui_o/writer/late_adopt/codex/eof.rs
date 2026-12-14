use super::{Baseline, Taken, Takeover};
use crate::services::tui_o::writer::host::{Custody, FencedFacts, HostIo};
use crate::services::tui_o::writer::{activation, adoption};

pub(super) async fn take<I: HostIo>(
    takeover: &Takeover<'_, I>,
    at: Baseline,
) -> Result<bool, Taken> {
    let (io, channel, provider) = (takeover.io, takeover.channel, takeover.provider);
    let (candidate, gate, store) = (takeover.candidate, takeover.gate, takeover.store);
    let still_host = || candidate.first_ready() && takeover.newest(at) == at;
    let sends = {
        let _adoption = candidate.lock();
        if !still_host() {
            return Ok(false);
        }
        candidate.sends()
    };
    if activation::body_in_flight(sends) {
        return Err(Taken::Retry("body send in flight".into()));
    }
    let events = takeover.events()?;
    let Some((source, binding)) =
        adoption::current_binding(&events).filter(|(_, binding)| binding.seq <= at.seq)
    else {
        return Ok(false);
    };
    let (source, binding) = (source.clone(), binding.clone());
    let pin = tokio::task::spawn_blocking(move || adoption::codex_end(&source));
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
            return Err(Taken::Retry(format!("{queued_bodies} queued bodies")));
        }
        let mut failure = None;
        let sources = || {
            let events = takeover.events().map_err(|taken| {
                let detail = taken.detail().to_owned();
                failure = Some(taken);
                detail
            })?;
            let current = adoption::current_binding(&events).map(|(_, event)| event);
            if current != Some(&binding) || candidate.sends() != sends || !still_host() {
                return Err("the bound rollout changed before EOF activation".into());
            }
            pinned.unchanged()?;
            Ok(vec![pinned.init()])
        };
        let local =
            || Ok(io.local_custody(channel, provider)? != Custody::Free || io.relaying(channel));
        gate.admit(|epoch| {
            (epoch == expected).then(|| {
                activation::activate_with(store, channel, Ok(facts), local, candidate, sources)
            })
        })
        .flatten()
        .ok_or_else(changed)?
        .map_err(|detail| failure.unwrap_or(Taken::Retry(detail)))
    })();
    if let Err(error) = hold.release().await {
        tracing::warn!(channel, %error, "[tui_o] intake fence rollback failed");
    }
    taken.map(|()| true)
}
