use super::*;

#[derive(Default)]
pub(super) struct Decision {
    pub(super) source: Option<events::SourceId>,
    prior: Option<(String, Option<PathBuf>)>,
}

impl Decision {
    pub(super) fn resume(source: Option<events::SourceId>) -> Self {
        Self {
            source,
            prior: None,
        }
    }

    fn lost(session: &str, path: Option<PathBuf>) -> Self {
        Self {
            source: None,
            prior: Some((session.to_owned(), path)),
        }
    }

    pub(super) fn after_dead_resume(
        turn: &HerdrTurn<'_>,
        runtime: &Handle,
        overlay: &ProviderAuthOverlay,
        row: i64,
        switched: Option<&str>,
    ) -> Self {
        use crate::services::tmux_common::{claude_session_auth, claude_session_auth_matches};
        let logical = &turn.owner.logical_key;
        let pinned = events::pinned_source_at(turn.channel_id, logical);
        let pin = pinned.as_ref().ok().and_then(Option::as_ref);
        let Some(session) = switched
            .or_else(|| pin.map(|(source, _)| source.session_id.as_str()))
            .or(turn.session_id)
        else {
            return Self::default();
        };
        let path = || {
            if pinned.is_err() {
                return None;
            }
            if !claude_session_auth_matches(logical, session, &overlay.profile_id).ok()? {
                if switched.is_some() || !claude_session_auth(logical, "").ok()??.is_empty() {
                    return None;
                }
                let (source, at) = pin?;
                let binding = latest_logged(turn.channel_id, logical)?;
                let target = runtime
                    .block_on(resume_plan::load_target_pg(turn.pool, row))
                    .ok()??;
                if binding.channel_id != turn.channel_id
                    || binding.provider != "claude"
                    || target["owner"] != serde_json::json!(turn.owner)
                    || target["profile"] != overlay.profile_id
                    || target["provider_root"] != operator_claude_root(overlay)?.to_str()?
                    || target["binding_nonce"] != binding.execution_nonce.as_deref()?
                    || target["binding_version"] != binding.seq
                    || target["source"] != serde_json::json!(source)
                    || target["pinned_at"] != serde_json::json!(at)
                {
                    return None;
                }
            }
            let source = session_handoff::transcript_file(
                Path::new(turn.working_dir),
                session,
                overlay.home.as_deref(),
            )
            .ok()??;
            let path = allowed_path(&source, overlay, pin.map(|(file, _)| file))?;
            let (file, at) = pin.map_or((&source, None), |(file, at)| (file, *at));
            (verified_file(file, at).ok()?.as_ref() == Some(&source)).then_some(path)
        };
        Self::lost(session, path())
    }

    pub(super) fn instructions<'a>(
        &self,
        turn: &HerdrTurn<'a>,
    ) -> Option<std::borrow::Cow<'a, str>> {
        let previous = self
            .prior
            .as_ref()
            .map(|(id, path)| (id.as_str(), path.as_deref()));
        crate::services::claude::fresh_notice::launch_prompt(
            turn.system_prompt,
            turn.cancel.as_deref(),
            Some(turn.channel_id),
            previous.filter(|_| self.source.is_none()),
        )
    }
}

fn allowed_path(
    source: &events::SourceId,
    overlay: &ProviderAuthOverlay,
    pin: Option<&events::SourceId>,
) -> Option<PathBuf> {
    let path = &source.path;
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || file_match(source, file_identity(&meta)) != FileMatch::Exact {
        return None;
    }
    if pin.is_some_and(|pin| !same_file(source, pin)) {
        return None;
    }
    let root = operator_claude_root(overlay)?;
    let canonical_root = root.canonicalize().ok()?;
    let relative = path
        .strip_prefix(&root)
        .or_else(|_| path.strip_prefix(&canonical_root))
        .ok()?;
    let canonical = path.canonicalize().ok()?;
    (canonical == canonical_root.join(relative)
        && canonical.file_stem()?.to_str()? == source.session_id
        && canonical.extension()? == "jsonl"
        && crate::config::test_instance::environment::validate_path(&canonical).is_ok())
    .then_some(canonical)
}

pub(super) fn resumed_session(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    overlay: &ProviderAuthOverlay,
    selected: &Selection,
) -> Result<Decision, String> {
    let target = (turn.pool, turn.channel_id);
    if let Some(source) = &selected.missing {
        announce_herdr(
            runtime,
            target,
            &source.session_id,
            Lost::Missing(&source.path),
        );
        return Ok(Decision::lost(&source.session_id, None));
    }
    let Some(session) = selected.session.as_deref() else {
        if let Some(replaced) = &selected.replaced {
            announce_herdr(runtime, target, replaced, Lost::Replaced);
            return Ok(Decision::lost(replaced, None));
        }
        return Ok(Decision::default());
    };
    let logical = &turn.owner.logical_key;
    let profile = &overlay.profile_id;
    if !crate::services::tmux_common::claude_session_auth_matches(logical, session, profile)? {
        announce_herdr(runtime, target, session, Lost::OtherAccount);
        return Ok(Decision::lost(session, None));
    }
    let working_dir = Path::new(turn.working_dir);
    let home = overlay.home.as_deref();
    let Some(source) = session_handoff::transcript_file(working_dir, session, home)? else {
        if selected.renumbered.is_some() {
            return Err("resume transcript differs from the approved target".into());
        }
        use crate::services::claude_tui::transcript_tail::claude_transcript_path;
        let missing = claude_transcript_path(working_dir, session, home)?;
        announce_herdr(runtime, target, session, Lost::Missing(&missing));
        return Ok(Decision::lost(session, None));
    };
    if selected
        .renumbered
        .as_ref()
        .is_some_and(|verified| verified != &source)
    {
        return Err("resume transcript differs from the approved target".into());
    }
    let Some(offset) = session_handoff::resume_offset(turn.channel_id, &source)? else {
        announce_herdr(runtime, target, session, Lost::Unresumable);
        let pin = selected.target.as_ref().map(|target| &target.source);
        let path = allowed_path(&source, overlay, pin);
        return Ok(Decision::lost(session, path));
    };
    if !std::fs::metadata(&source.path).is_ok_and(|meta| {
        file_match(&source, file_identity(&meta)) == FileMatch::Exact && meta.len() >= offset
    }) {
        return Err("resume transcript shrank or changed identity before launch".into());
    }
    Ok(Decision::resume(Some(source)))
}
