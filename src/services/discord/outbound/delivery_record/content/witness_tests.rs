use super::*;

const SESSION: &str = "adk-claude-5551";
const CHANNEL: ChannelId = ChannelId::new(5551);

fn has_witness(generation: i64, body: &str) -> bool {
    recent_delivered_content_matches_for_generation(
        &ProviderKind::Claude,
        CHANNEL,
        generation,
        body,
    )
}

fn live_matches(body: &str) -> bool {
    recent_delivered_content_matches(&ProviderKind::Claude, CHANNEL, SESSION, body)
}

#[cfg(unix)]
#[test]
fn dlq_witness_uses_row_generation_after_current_generation_changes() {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::set_agentdesk_root_for_test(root.path());
    let marker = crate::services::session_host::session_temp_path(SESSION, "generation");
    fs::write(&marker, "fixture").unwrap();
    filetime::set_file_mtime(&marker, filetime::FileTime::from_unix_time(0, 42)).unwrap();
    let original = current_generation_mtime_ns(SESSION);
    assert_eq!(original, 42);
    let path = delivery_record_path(&ProviderKind::Claude, CHANNEL.get()).unwrap();
    for (channel, body) in [(6662, "가나"), (5551, "다른"), (5551, "가나다라")] {
        record_delivered_content_fingerprint_at(&path, channel, body, original, now_epoch_ms())
            .unwrap();
        assert!(!has_witness(original, "가나"), "{channel} {body}");
    }
    record_delivered_content_fingerprint(&ProviderKind::Claude, CHANNEL, SESSION, "가나");
    filetime::set_file_mtime(&marker, filetime::FileTime::from_unix_time(0, 99)).unwrap();
    assert_eq!(current_generation_mtime_ns(SESSION), 99);
    assert!(has_witness(original, "가나"));
    assert!(!live_matches("가나"));
    record_delivered_content_fingerprint(&ProviderKind::Claude, CHANNEL, SESSION, "다라");
    assert!(live_matches("다라"));
    assert!(!has_witness(original, "다라"));
}
