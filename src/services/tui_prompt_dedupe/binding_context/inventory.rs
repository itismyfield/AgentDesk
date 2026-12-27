use super::*;

pub(super) fn read_hook_context(path: &Path) -> io::Result<BindingContext> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(CONTEXT_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CONTEXT_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "context exceeds size limit",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn verified_codex_execution_root(
    channel: u64,
    source: &Path,
    (logical, nonce): (&str, &str),
    started: DateTime<Utc>,
) -> Option<PathBuf> {
    let context = execution_context("codex", nonce).ok()?;
    let root = context.provider_root?;
    if context.channel_id != Some(channel)
        || context.tmux_session != logical
        || context.owner_runtime_root != session_host::current_tmux_owner_marker()
        || context.created_at > started
        || !fs::canonicalize(source)
            .ok()?
            .starts_with(fs::canonicalize(&root).ok()?)
    {
        return None;
    }
    Some(root)
}
