use super::{Taken, Takeover};
use crate::services::tui_o::writer::host::HostIo;
use crate::services::tui_o::writer::{activation, adoption};

pub(super) async fn take<I: HostIo>(takeover: &Takeover<'_, I>, after: u64) -> Result<bool, Taken> {
    let candidate = takeover.candidate;
    if !candidate.first_ready() {
        return Ok(false);
    }
    let events = takeover.events()?;
    let Some((source, binding)) =
        adoption::current_binding(&events).filter(|(_, binding)| binding.seq <= after)
    else {
        return Ok(false);
    };
    let (source, binding) = (source.clone(), binding.clone());
    let pin = tokio::task::spawn_blocking(move || adoption::codex_end(&source));
    let pinned = pin
        .await
        .map_err(|error| Taken::Retry(error.to_string()))?
        .map_err(Taken::Retry)?;
    let write = |(facts, queued_bodies): (activation::ActivationFacts, i64)| {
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
            if current != Some(&binding) || !candidate.first_ready() {
                return Err("the bound rollout changed before EOF activation".into());
            }
            pinned.unchanged()?;
            Ok(vec![pinned.init()])
        };
        activation::activate_with(
            takeover.store,
            takeover.channel,
            Ok(facts),
            candidate,
            sources,
        )
        .map_err(|detail| failure.unwrap_or(Taken::Retry(detail)))
    };
    takeover.under_fence(write).await.map(|()| true)
}
