use crate::services::discord::runtime_store::durable_publish::flush_probe::{Plan, Step, Watch};
use crate::services::tui_input::human_frame::{history as h, idle};

#[test]
fn a_ledger_rewrite_confirms_unless_a_directory_fsync_fails() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let t = dir.path().join("native.jsonl");
    std::fs::write(&t, "").unwrap();
    let ledger = h::path().unwrap();
    let write =
        |id: &str| super::seed_old_entry(("claude", "pane", id, "7"), &t, 0, &idle("a", "7", id));
    if cfg!(unix) {
        let fail = vec![Step::ParentSync];
        let _failing = Watch::new(ledger.parent().unwrap(), Plan { fail, block: None });
        let refused = write("k0").unwrap_err();
        assert!(refused.contains("publication unconfirmed"), "{refused}");
    }
    write("k1").unwrap();
    let bytes = std::fs::read(&ledger).unwrap();
    assert!(bytes.starts_with(super::journal::PREFIX.as_bytes()));
}
