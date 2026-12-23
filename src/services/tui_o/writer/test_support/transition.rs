use super::*;

/// A switched-over channel `a`, whose startup bind is seq 1, and an owned gateway.
pub fn started(body: &[u8]) -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let (harness, path, source) = switched_over(body);
    let bindings = Arc::new(FakeBindings::new());
    let target = BindingTarget::Source(source.clone());
    bindings.commit(bound(1, None, target, BindingCause::Startup, None));
    harness.gate.acquired();
    (harness, path, source, bindings)
}

pub fn transcript(beside: &Path, name: &str, session: &str, body: &[u8]) -> (PathBuf, SourceId) {
    let path = beside.with_file_name(name);
    std::fs::write(&path, body).unwrap();
    let source = source_id_for(session, &path).unwrap();
    (path, source)
}

/// A bind of `new` in pane `tmux`, named by hook `hook` (empty for a record no hook made).
pub fn hop_at(
    seq: u64,
    tmux: &str,
    old: Option<&SourceId>,
    new: &SourceId,
    cause: BindingCause,
    hook: &str,
) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    let mut event = bound(seq, old, target, cause, None);
    event.tmux_session = tmux.into();
    if let BindingRecord::Bound { evidence, .. } = &mut event.record {
        evidence.hook_event = hook.into();
    }
    event
}
