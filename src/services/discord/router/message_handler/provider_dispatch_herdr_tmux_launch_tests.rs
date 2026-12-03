//! Real tmux Claude launches whose sessions move to Herdr or come back from it.

use super::*;
use crate::services::provider_teardown::test_support::{FakeTmux, cleared};
use crate::services::tui_prompt_dedupe::binding_context::{
    CapturedContext, HookBindingEnvelope, execution_context,
};

/// O's cursor over all of `path`, with the prefix hash its writer keeps.
pub(super) fn read_through(path: &Path, session: &str) {
    use crate::services::tui_o::store::spool::{Cursor, source_key};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let body = std::fs::read(path).unwrap();
    let meta = std::fs::metadata(path).unwrap();
    let source = crate::services::tui_o::shadow::SourceId {
        session_id: session.to_owned(),
        path: path.to_path_buf(),
        dev: meta.dev(),
        ino: meta.ino(),
    };
    let root = crate::config::runtime_root().unwrap();
    let dir = root
        .join("o_store")
        .join(CHANNEL.to_string())
        .join("cursor");
    std::fs::create_dir_all(&dir).unwrap();
    let cursor = Cursor {
        source: source.clone(),
        captured_through: body.len() as u64,
        prefix_hash: hex::encode(Sha256::digest(&body)),
        retired: false,
        transition_cleanup: None,
    };
    let file = dir.join(format!("{}.json", source_key(&source)));
    std::fs::write(file, serde_json::to_vec(&cursor).unwrap()).unwrap();
}

