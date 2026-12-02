use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::services::tui_o::shadow::tap::{ToolCardsConfig, TuiOConfig};
use crate::services::tui_o::store::fault::{self, Step};

fn reader(root: &Path) -> Arc<dyn Fn() -> bool + Send + Sync> {
    ToolCardSwitch::for_root(root, 123, Arc::new(|| true))
}

#[test]
fn malformed_wrong_schema_and_oversized_preferences_fail_closed() {
    for bytes in [
        b"broken".to_vec(),
        br#"{"schema":2,"enabled":true,"by":1,"at":"2026-10-19T00:00:00Z"}"#.to_vec(),
        vec![b' '; MAX_BYTES as usize + 1],
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(DIR_NAME)).unwrap();
        fs::write(path(root.path(), 123), bytes).unwrap();
        assert!(!reader(root.path())());
        assert!(status(root.path(), 123).is_err());
    }
}

#[test]
fn roots_are_isolated_and_old_config_shape_accepts_the_new_key() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    set(first.path(), 123, false, 456).unwrap();
    assert!(!reader(first.path())());
    assert!(reader(second.path())());
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct OldConfig {
        writer: super::super::super::shadow::tap::WriterChannelsConfig,
    }
    let old: OldConfig = serde_yaml::from_str("tool_cards:\n  enabled: true\n").unwrap();
    assert!(old.writer.channels.is_empty());
    let future: ToolCardsConfig =
        serde_yaml::from_str("enabled: true\nfuture_option: true\n").unwrap();
    assert!(future.enabled);
}
