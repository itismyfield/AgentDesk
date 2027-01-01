use super::*;

pub fn daemon_restart(session: &str) {
    let mut state = ledger();
    state.entries.retain(|source, _| source.session != session);
    state.starts.retain(|(started, _), _| started != session);
    state.dialogs.remove(session);
}

pub fn pre_source(session: &str, path: &Path) {
    let source = Source::current(session, Some(path)).unwrap_or_else(|| Source {
        session: session.into(),
        nonce: source::nonce(session).flatten(),
        native: path.file_stem().unwrap().to_string_lossy().into_owned(),
        path: path.into(),
    });
    let mut state = ledger();
    state
        .entries
        .retain(|old, _| old.session != session || old == &source);
    state.entries.entry(source).or_insert_with(|| Entry {
        start: true,
        ..Entry::default()
    });
}

pub fn forget_session(session: &str) {
    let mut state = ledger();
    state.entries.retain(|source, _| source.session != session);
    state.starts.retain(|(logical, _), _| logical != session);
    state.dialogs.remove(session);
}
