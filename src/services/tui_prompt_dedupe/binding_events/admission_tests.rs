use std::sync::mpsc;
use std::time::Duration;

use super::*;

struct BindingRoot(Option<PathBuf>);

impl BindingRoot {
    fn enter(root: &Path) -> Self {
        let saved = test_root();
        set_test_root(Some(root));
        Self(saved)
    }
}

impl Drop for BindingRoot {
    fn drop(&mut self) {
        set_test_root(self.0.as_deref());
    }
}

fn pending(channel: u64, path: &Path) {
    let proposal = Proposal {
        channel_id: channel,
        provider: "claude",
        tmux_session: "p5-admission",
        session_id: path.file_stem().and_then(|stem| stem.to_str()),
        path: path.to_str().unwrap(),
        replaced: None,
        cause: CauseSource::Observed,
        hook: None,
    };
    assert_eq!(record_pending(&proposal).unwrap(), PendingRecord::Recorded);
}

#[test]
fn cold_admission_recovers_only_the_uncommitted_tail() {
    let root = tempfile::tempdir().unwrap();
    let _scope = BindingRoot::enter(root.path());
    let channel = 6_325_805;
    pending(channel, &root.path().join("a.jsonl"));
    let path = log_path(channel).unwrap().unwrap();
    let bytes = fs::read(&path).unwrap();
    forget_channel_for_tests(channel);
    let mut torn = bytes.clone();
    torn.extend_from_slice(b"{\"seq\":2");
    fs::write(&path, &torn).unwrap();
    assert_eq!(*subscribe_binding_events(channel).unwrap().borrow(), 1);
    assert!(lock_logs().get(&path).unwrap().writer.is_none());
    assert_eq!(fs::read(&path).unwrap(), torn);
    assert_eq!(admit_committed_seq(channel, 1, || 1).unwrap(), Some(1));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(binding_events_since(channel, 0).unwrap().len(), 1);
}
