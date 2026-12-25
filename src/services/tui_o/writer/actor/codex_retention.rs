/// One bind of an old source: the binding row, the row naming its file, and the binding's pane.
pub(crate) struct Bind<'a> {
    pub seq: u64,
    pub binder_seq: u64,
    pub pane: &'a str,
    pub nonce: &'a str,
}

/// The old source's last bind, when every bind ran in `pane` before the hop at `seq` under a
/// known execution nonce; a later bind means the source was taken up again.
pub(crate) fn last_bind<'a>(
    binds: impl IntoIterator<Item = Result<Bind<'a>, &'static str>>,
    seq: u64,
    pane: &str,
) -> Result<Bind<'a>, &'static str> {
    let mut last: Option<Bind<'a>> = None;
    for bind in binds {
        let bind = bind?;
        if bind.pane != pane {
            return Err("codex_retention_binding_ambiguous");
        }
        if last.as_ref().is_none_or(|last| bind.seq > last.seq) {
            last = Some(bind);
        }
    }
    let last = last.ok_or("codex_retention_binding_missing")?;
    if last.nonce.trim().is_empty() {
        return Err("codex_retention_nonce_unknown");
    }
    if last.binder_seq >= seq {
        return Err("codex_retention_source_revisited");
    }
    Ok(last)
}

/// The same-pane basis: whether the execution now in the bind's pane replaced its binder;
/// `None` when the pane differs.
pub(crate) fn superseded(bind: &Bind, pane: &str, nonce: &str) -> Option<bool> {
    (bind.pane == pane).then(|| bind.nonce != nonce)
}
