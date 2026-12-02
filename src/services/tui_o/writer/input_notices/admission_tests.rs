use crate::services::tmux_common as tc;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, SourceRange, UnitKey, UnitKind};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::ledger::input_notices::{NoticeEntry, NoticeEvidence};
use crate::services::tui_o::store::{Initialized, OStore, StoreConfig, clear_end};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_o::writer::pieces::PieceWork;
use crate::services::tui_prompt_dedupe::binding_events as p5;
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub(crate) struct BindingRoot(Option<PathBuf>);

impl Drop for BindingRoot {
    fn drop(&mut self) {
        p5::set_test_root(self.0.as_deref());
    }
}

pub(crate) fn bind(
    runtime: &Path,
    channel: u64,
    source: &SourceId,
    logical: &str,
    nonce: &str,
) -> BindingRoot {
    bind_as(
        runtime,
        channel,
        source,
        logical,
        nonce,
        p5::BindingCause::Startup,
    )
}

fn bind_as(
    runtime: &Path,
    channel: u64,
    source: &SourceId,
    logical: &str,
    nonce: &str,
    cause: p5::BindingCause,
) -> BindingRoot {
    let previous = p5::test_root();
    p5::set_test_root(Some(runtime));
    let marker = PathBuf::from(tc::session_temp_path(logical, "spawn_nonce"));
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(marker, nonce).unwrap();
    let proposal = p5::Proposal {
        channel_id: channel,
        provider: "claude",
        tmux_session: logical,
        session_id: Some(&source.session_id),
        path: source.path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Hook(cause),
        hook: None,
    };
    assert_eq!(
        p5::record_verified(&proposal, source).unwrap(),
        p5::Committed::Appended
    );
    let events = p5::records_strict(channel).unwrap().unwrap();
    assert_eq!(
        events.last().unwrap().execution_nonce.as_deref(),
        Some(nonce)
    );
    BindingRoot(previous)
}
