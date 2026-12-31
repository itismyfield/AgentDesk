use super::*;
use crate::services::tui_o::writer::host;

impl BootChannels {
    fn changed_channels(&self, next: &Self) -> BTreeSet<u64> {
        let binding = |boot: &Self, id: &u64| {
            (
                boot.bindings.contains(id),
                boot.tui_bindings.contains(id),
                boot.selected().contains(id),
                boot.agy.selected.contains(id),
                boot.dormant_channels.contains(id),
                boot.kinds.get(id).copied(),
                boot.sites.get(id).cloned(),
            )
        };
        let mut changed: BTreeSet<_> = self
            .bindings
            .union(&next.bindings)
            .filter(|id| binding(self, id) != binding(next, id))
            .copied()
            .collect();
        for (id, _, parent) in self.thread_relations() {
            if parent.is_some_and(|p| changed.contains(&p)) {
                changed.insert(id);
            }
        }
        for id in self.agy_destinations() {
            if self
                .agy_target(id)
                .is_some_and(|t| changed.contains(&t.logical_channel))
            {
                changed.insert(id);
            }
        }
        changed
    }

    fn retain_running(&mut self, old: &Self, changed: &BTreeSet<u64>) {
        old.children.replace_changed(&self.children, changed);
        self.updates = old.updates.clone();
        self.children = old.children.clone();
        let mut agy = old.agy.clone();
        agy.selected = std::mem::take(&mut self.agy.selected);
        agy.channels = std::mem::take(&mut self.agy.channels);
        self.agy = agy;
        for (&id, candidate) in &old.candidates {
            if !changed.contains(&id) {
                self.candidates.insert(id, candidate.clone());
            }
        }
        self.execution = old.execution.clone();
        self.execution_install = old.execution_install.clone();
        self.execution_refresh = old.execution_refresh.clone();
        self.execution_read_pool = old.execution_read_pool.clone();
        self.executions().retain(|id, _| !changed.contains(id));
        self.turn = old.turn.clone();
    }
}

pub async fn reconcile_channels<G>(
    config: &Arc<Config>,
    idle: impl AsyncFnOnce(BTreeSet<u64>) -> Option<G>,
) -> bool {
    let Some(old) = boot() else { return false };
    old.updates
        .reconcile_channels(config, async || refresh(config, idle).await)
        .await
}

async fn refresh<G>(
    config: &Config,
    idle: impl AsyncFnOnce(BTreeSet<u64>) -> Option<G>,
) -> Result<bool> {
    let Some(old) = boot() else { return Ok(false) };
    let mut next = BootChannels::validate(config)?;
    ensure!(
        old.configured_id == next.configured_id,
        "node identity changed"
    );
    if *old == next && old.bindings == next.bindings && old.tui_bindings == next.tui_bindings {
        return Ok(true);
    }
    let changed = old.changed_channels(&next);
    let Some(_gates) = idle(changed.clone()).await else {
        return Ok(false);
    };
    let writers = host::process_readiness();
    for &id in &changed {
        if writers.undelivered(id).is_some()
            && !matches!(host::no_debt(id, &[]).await, Ok((None | Some(0), None)))
        {
            return Ok(false);
        }
    }
    next.late_adopt_capable = old.late_adopt_capable;
    let root = old.store_root.clone();
    let config_for_store = config.clone();
    let mut next = tokio::task::spawn_blocking(move || {
        children::seeded_from_store(next, &config_for_store, root.as_deref())
    })
    .await??;
    next.refuse_explicit_off(config)?;
    crate::config::session_hosts::refresh_bindings(config)?;
    for &id in &changed {
        writers.retire(id).await;
    }
    next.retain_running(&old, &changed);
    *BOOT
        .get()
        .expect("installed channel policy")
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Arc::new(next);
    Ok(true)
}
