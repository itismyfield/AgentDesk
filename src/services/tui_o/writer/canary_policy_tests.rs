use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::capture::SourceCapture;
use crate::services::tui_o::shadow::{
    CaptureOutcome, CaptureSource, MAX_READ_BYTES, ShadowProvider, SourceId, UnitKey, UnitKind,
};
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::actor::{run_channel, spawn_if_enabled};
use crate::services::tui_o::writer::binding::{BindingCause, BindingTarget};
use crate::services::tui_o::writer::deliver::ChannelWriter;
use crate::services::tui_o::writer::test_support::*;
use crate::services::tui_o::writer::{AlarmSink, WriterAlarm};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[path = "fresh_resume_tests.rs"]
pub(crate) mod fresh_resume;

use crate::services::tui_prompt_dedupe::{
    self as dedupe,
    binding_context::{
        BINDING_HEADER, BindingContext, CapturedContext, HookBindingEnvelope, ObservedHookProcess,
        PreparedIncarnation,
    },
};

pub(crate) const CANARY_CHANNEL: u64 = crate::services::codex_tui::canary::CANARY_CHANNEL;
pub(crate) const CANARY_TMUX: &str = crate::services::codex_tui::canary::CANARY_TMUX;
const ID: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";

fn context(root: &Path, tmux: &str, policy: &str) -> BindingContext {
    BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: Utc::now(),
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        tmux_session: tmux.into(),
        channel_id: Some(CANARY_CHANNEL),
        owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
        host: None,
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(root.canonicalize().unwrap()),
        first_prompt_digest: None,
        source_policy: Some(policy.into()),
        resume_start: None,
    }
}

fn publish_nonce(context: &BindingContext) {
    let marker =
        crate::services::tmux_common::session_temp_path(&context.tmux_session, "spawn_nonce");
    std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &context.execution_nonce).unwrap();
}

fn output_line(kind: &str, payload: serde_json::Value) -> Vec<u8> {
    format!("{}\n", serde_json::json!({"type":kind,"payload":payload})).into_bytes()
}

