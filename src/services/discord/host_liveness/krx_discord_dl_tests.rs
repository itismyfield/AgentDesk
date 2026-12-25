#[path = "../runtime_store/durable_publish_tests.rs"]
mod runtime_store_durable_publish;
#[path = "../session_transition_tests.rs"]
mod session_transition;

use super::{
    historical_execution_ended, terminal_evidence_allows_mailbox_release, tui_structurally_idle,
};
use crate::services::provider::cancel_token_cleanup::authority::TmuxBinding;
use crate::services::provider::{CancelToken, ProviderKind};
use std::sync::Arc;

#[test]
fn a_retired_host_marker_does_not_authorize_mailbox_release() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let name = root.path().file_name().unwrap().to_string_lossy();
    let marker = crate::services::session_host::session_temp_path(&name, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    let token = Arc::new(CancelToken::new());
    *token.tmux_binding.lock().unwrap() = Some(TmuxBinding::NameOnly {
        name: name.to_string(),
    });
    for evidence in ["tmux", "herdr", "unrecognized"] {
        std::fs::write(&marker, evidence).unwrap();
        assert!(!historical_execution_ended(&name), "{evidence}");
        let idle = tui_structurally_idle(&ProviderKind::Claude, &token);
        assert_eq!(idle, None, "{evidence}");
        assert!(!terminal_evidence_allows_mailbox_release(true, true, idle));
    }
}
