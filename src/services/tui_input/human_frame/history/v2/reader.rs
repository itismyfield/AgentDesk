//! Readers borrow the process registry's one decoded history instead of parsing the file again.
use super::*;

pub(in super::super) struct NoticeRegistration<'a> {
    pub namespace: &'a str,
    pub key: &'a Value,
    pub frame_hash: &'a str,
    pub class_hash: &'a str,
    pub source: Option<&'a Source>,
}

pub(super) fn view<T>(
    path: &Path,
    apply: impl FnOnce(Option<&Snapshot>) -> T,
) -> Result<T, String> {
    let registry = Registry::shared(path.to_path_buf());
    let mut cache = registry.cached.lock().unwrap_or_else(|e| e.into_inner());
    let present = cache.refresh_reader(path)?;
    if cache.needs_import() {
        drop(cache);
        return registry.inspect(|state| Ok(apply(Some(state))));
    }
    Ok(apply(present.then(|| cache.state()).flatten()))
}

pub(in super::super) fn known(path: &Path, hashes: &[String]) -> Option<bool> {
    view(path, |state| {
        let state = state?;
        let passive = || (state.passive.iter()).filter(|p| p.state != collision::ABANDONED);
        let bound = (state.live.iter().map(|b| &b.entry))
            .chain(passive().filter_map(|p| p.entry.as_ref()))
            .map(|e| &e.class_hash);
        let unbound = (state.planned.iter())
            .chain(passive().filter_map(|p| p.registration.as_ref()))
            .map(|r| &r.frame.class_hash);
        Some(bound.chain(unbound).any(|class| hashes.contains(class)))
    })
    .ok()
    .flatten()
}

pub(in super::super) fn screen_frames(path: &Path) -> Option<Vec<(String, String)>> {
    view(path, |state| {
        let state = state?;
        let retained = (state.passive.iter())
            .filter(|p| p.state == "retained")
            .filter_map(|p| p.entry.as_ref());
        let entries = state.live.iter().map(|b| &b.entry).chain(retained);
        Some(
            entries
                .filter(|e| e.provider == "claude" && e.events.is_empty())
                .filter(|e| !e.screen_prefix.is_empty())
                .map(|e| (e.session.clone(), e.screen_prefix.clone()))
                .collect(),
        )
    })
    .ok()
    .flatten()
}

pub(in super::super) fn unscoped_store(path: &Path) -> Result<Option<Arc<Store>>, String> {
    owned_store(path, false, |_| true, || {})
}

pub(in super::super) fn append_store(path: &Path) -> Result<Option<Arc<Store>>, String> {
    owned_store(path, true, |_| true, || {})
}

pub(in super::super) fn observed_store(
    path: &Path,
    provider: &str,
    session: &str,
    hashes: &[String],
    on_materialize: impl FnMut(),
) -> Result<Arc<Store>, String> {
    let include = |candidate: &OwnedEntry<'_>| match candidate {
        OwnedEntry::Bound(e) => {
            e.provider == provider
                && e.session == session
                && (e.append.is_some() || hashes.contains(&e.class_hash))
        }
        OwnedEntry::Unbound(r) => {
            let attempt = &r.key["attempt"];
            attempt["provider"].as_str().unwrap_or_default() == provider
                && attempt["target"]["owner"].as_str().unwrap_or_default() == session
                && hashes.contains(&r.frame.class_hash)
        }
    };
    match owned_store(path, false, include, on_materialize)? {
        Some(store) => Ok(store),
        None => read(path).map(Arc::new),
    }
}

fn owned_store(
    path: &Path,
    append: bool,
    include: impl Fn(&OwnedEntry<'_>) -> bool,
    on_materialize: impl FnMut(),
) -> Result<Option<Arc<Store>>, String> {
    view(path, |state| {
        state.map(|state| {
            let mut candidates = (state.live.iter().map(|b| &b.entry))
                .chain(state.passive.iter().filter_map(|p| p.entry.as_ref()));
            if append && !candidates.any(|e| e.append.is_some()) {
                return Arc::default();
            }
            let selected = owned(state, include, on_materialize);
            let entries = selected.map(|(entry, _)| entry).collect();
            Arc::new(Store { entries })
        })
    })
}

pub(in super::super) fn select_notice_rows<T>(
    path: &Path,
    session: &str,
    mut project: impl FnMut(Option<&Entry>, Option<NoticeRegistration<'_>>) -> T,
) -> Result<Option<Vec<T>>, String> {
    view(path, |state| {
        let state = state?;
        let live = (state.live.iter()).map(|b| (Some(&b.entry), Some(&b.registration)));
        let passive = (state.passive.iter())
            .filter(|p| p.state != collision::ABANDONED)
            .map(|p| (p.entry.as_ref(), p.registration.as_ref()));
        let planned = state.planned.iter().map(|r| (None, Some(r)));
        let own = |(entry, registration): &(Option<&Entry>, Option<&Registration>)| {
            let (provider, owner) = match (entry, registration) {
                (Some(e), _) => (Some(e.provider.as_str()), Some(e.session.as_str())),
                (None, Some(r)) => {
                    let attempt = &r.key["attempt"];
                    (
                        attempt["provider"].as_str(),
                        attempt["target"]["owner"].as_str(),
                    )
                }
                (None, None) => (None, None),
            };
            provider == Some("claude") && owner == Some(session)
        };
        Some(
            live.chain(passive)
                .chain(planned)
                .filter(own)
                .map(|(entry, registration)| {
                    project(
                        entry,
                        registration.map(|r| NoticeRegistration {
                            namespace: &r.namespace,
                            key: &r.key,
                            frame_hash: &r.frame.hash,
                            class_hash: &r.frame.class_hash,
                            source: r.source.as_ref(),
                        }),
                    )
                })
                .collect(),
        )
    })
}

pub(in super::super) fn notice_rows(
    path: &Path,
    session: &str,
) -> Result<Option<Vec<(bool, bool)>>, String> {
    select_notice_rows(path, session, |entry, registration| {
        (entry.is_some(), registration.is_some())
    })
}

pub(in super::super) fn discord_stop_entries(
    path: &Path,
    (session, native_session, transcript): (&str, &str, &Path),
) -> Result<Vec<Entry>, String> {
    std::fs::metadata(path).map_err(|error| error.to_string())?;
    view(path, |state| {
        let Some(state) = state else {
            return Ok(Vec::new());
        };
        let file = file_id(&std::fs::metadata(transcript).map_err(|error| error.to_string())?);
        let live = state.live.iter().map(|b| (&b.entry, &b.registration));
        let passive = (state.passive.iter())
            .filter(|p| p.state != collision::ABANDONED)
            .filter_map(|p| Some((p.entry.as_ref()?, p.registration.as_ref()?)));
        let discord_key = |value: &Value| {
            value
                .as_u64()
                .is_some_and(crate::services::tui_input::input_key::is_discord_key)
        };
        let mut accepted = Vec::new();
        for (entry, registration) in live.chain(passive) {
            let key = &registration.key;
            let identity = &key["identity"];
            if entry.provider != "claude"
                || entry.session != session
                || entry.path != transcript
                || !native::same_file_at_path(entry.file, file)
                || entry.append.is_some()
                || key["attempt"]["nonce"].as_str() != Some(entry.id.as_str())
                || registration.frame.class_hash != entry.class_hash
                || !discord_key(&identity["primary"])
                || !identity["sources"].as_array().is_some_and(|sources| {
                    !sources.is_empty()
                        && sources
                            .iter()
                            .all(|source| discord_key(&source["message_id"]))
                })
            {
                continue;
            }
            let source = registration
                .source
                .as_ref()
                .ok_or("registration source missing")?;
            source.validate(key)?;
            if source.provider == "claude"
                && source.target["owner"] == session
                && source.session_id == native_session
                && source.transcript == transcript
                && source.file == entry.file
                && source.offset == entry.offset
            {
                accepted.push(entry.clone());
            }
        }
        Ok(accepted)
    })?
}
