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

#[test]
fn dlq_witness_rejects_unknown_generation_without_changing_live_fallback() {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::set_agentdesk_root_for_test(root.path());
    assert_eq!(current_generation_mtime_ns(SESSION), 0);
    record_delivered_content_fingerprint(&ProviderKind::Claude, CHANNEL, SESSION, "가나");
    assert!(live_matches("가나"));
    assert!(!has_witness(0, "가나"));
    assert!(!has_witness(42, "가나"));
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

#[test]
fn dlq_witness_rejects_expired_missing_or_unreadable_records() {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::set_agentdesk_root_for_test(root.path());
    let path = delivery_record_path(&ProviderKind::Claude, CHANNEL.get()).unwrap();
    assert!(!path.exists());
    assert!(!has_witness(42, "가나"));
    fs::create_dir_all(&path).unwrap();
    assert!(!has_witness(42, "가나"));
    fs::remove_dir(&path).unwrap();
    record_delivered_content_fingerprint_at(&path, CHANNEL.get(), "가나", 42, 1).unwrap();
    assert!(!has_witness(42, "가나"));
    record_delivered_content_fingerprint_for_generation(
        &ProviderKind::Claude,
        CHANNEL.get(),
        "가나",
        42,
    );
    assert!(has_witness(42, "가나"));
    fs::write(&path, b"{broken").unwrap();
    assert!(!has_witness(42, "가나"));
}
