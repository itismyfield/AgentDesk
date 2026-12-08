//! #8705: shared `<root>/<provider>/<token_hash>/<channel_id>.json` layout for the
//! abandon-request, status-panel-orphan and status-panel-singleton stores.

use std::path::{Path, PathBuf};

use crate::services::provider::ProviderKind;

pub(crate) fn provider_dir_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
) -> PathBuf {
    root.join(provider.as_str()).join(token_hash)
}

pub(crate) fn channel_file_path_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
) -> PathBuf {
    provider_dir_in_root(root, provider, token_hash).join(format!("{channel_id}.json"))
}
