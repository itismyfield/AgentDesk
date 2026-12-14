use super::*;

const XML: &[u8] =
    include_bytes!("../../../../tests/fixtures/limits_tracker/normalized-v1.xml.plist");
const BINARY_HEX: &str =
    include_str!("../../../../tests/fixtures/limits_tracker/normalized-v1.bplist.hex");
const NOW: i64 = 1_760_000_060_000;
const LOCAL: &str = "fixture-node";

const CONFIG: &[u8] = br#"{
  "instance_id": "fixture-node", "installation": "00000000-0000-4000-8000-000000000004",
  "app_version": "fixture-1", "source_file": "/fixtures/consented-snapshot.plist",
  "aliases": [
    {"provider":"claude","slot":"sample-alpha","account_number":1,"binding_version":1},
    {"provider":"claude","slot":"sample-beta","account_number":2,"binding_version":1},
    {"provider":"claude","slot":"sample-gamma","account_number":3,"binding_version":1},
    {"provider":"codex","slot":"sample-delta","account_number":1,"binding_version":1}
  ]
}"#;

fn source(config: &[u8], snapshot: Option<&[u8]>, path: &Path) -> Result<Vec<u8>, Problem> {
    match path.to_str() {
        Some("/fixtures/selected-config.json") => Ok(config.to_vec()),
        Some("/fixtures/consented-snapshot.plist") => {
            snapshot.map(<[u8]>::to_vec).ok_or(Problem::Missing)
        }
        _ => panic!("unapproved input"),
    }
}

fn parsed(config: &[u8], snapshot: Option<&[u8]>) -> Checked {
    checked(
        Some(Path::new("/fixtures/selected-config.json")),
        Some(LOCAL),
        NOW,
        |path| source(config, snapshot, path),
    )
    .unwrap()
    .unwrap()
}

#[test]
fn strict_opt_in_separates_four_accounts_in_xml_and_binary() {
    let summarize = |bytes: &[u8]| {
        parsed(CONFIG, Some(bytes))
            .status
            .unwrap()
            .into_iter()
            .map(|row| {
                let row = row.unwrap();
                let quota = &row.quota;
                (
                    quota.provider,
                    quota.account_number,
                    quota.buckets[0].utilization,
                    quota.buckets.len(),
                )
            })
            .collect::<Vec<_>>()
    };
    let expected = [
        (TrackerProvider::Claude, 1, Some(99.5), 3),
        (TrackerProvider::Claude, 2, Some(100.0), 1),
        (TrackerProvider::Claude, 3, None, 1),
        (TrackerProvider::Codex, 1, Some(0.0), 1),
    ];
    assert_eq!(summarize(XML), expected);
    let binary = hex::decode(BINARY_HEX.split_ascii_whitespace().collect::<String>()).unwrap();
    assert!(binary.starts_with(b"bplist00"));
    assert_eq!(summarize(&binary), expected);

    let reads = std::cell::Cell::new(0);
    let reader = |path: &Path| {
        reads.set(reads.get() + 1);
        source(CONFIG, Some(XML), path)
    };
    let path = Path::new("/fixtures/selected-config.json");
    assert!(checked(None, Some(LOCAL), NOW, reader).unwrap().is_none());
    assert!(checked(Some(path), None, NOW, reader).unwrap().is_none());
    assert!(
        checked(Some(path), Some("single-node"), NOW, reader)
            .unwrap()
            .is_none()
    );
    assert_eq!(reads.get(), 0);
    assert!(
        checked(Some(path), Some("different-node"), NOW, reader)
            .unwrap()
            .is_none()
    );
    assert_eq!(reads.get(), 1);
}

#[test]
fn unknown_formats_bad_windows_and_future_samples_fail_closed_independently() {
    let xml = std::str::from_utf8(XML).unwrap();
    for (good, invalid) in [
        (BUNDLE, "org.example.different"),
        ("fixture-1", "unverified-version"),
        (FORMAT, "unrecognized-format"),
        (
            "00000000-0000-4000-8000-000000000004",
            "00000000-0000-4000-8000-000000000005",
        ),
    ] {
        let bytes = xml.replacen(good, invalid, 1);
        assert!(matches!(
            parsed(CONFIG, Some(bytes.as_bytes())).status,
            Err(Problem::Unsupported)
        ));
    }
    assert!(matches!(parsed(CONFIG, None).status, Err(Problem::Missing)));
    assert!(matches!(
        parsed(CONFIG, Some(b"not a plist")).status,
        Err(Problem::Malformed)
    ));

    let text = xml
        .replacen("<real>0.5</real>", "<real>105.5</real>", 1)
        .replacen("<string>weekly_opus</string>", "<string>weekly</string>", 1)
        .replacen(
            "<integer>1760000010001</integer>",
            "<integer>1760000060001</integer>",
            1,
        );
    let rows = parsed(CONFIG, Some(text.as_bytes())).status.unwrap();
    assert!(
        rows[0].is_none(),
        "duplicate, invalid and unknown windows must not become a reading"
    );
    assert!(rows[1].is_none(), "future sample is not telemetry");
    assert!(rows[2].is_some(), "unmeasured is distinct from absent");
    assert_eq!(
        rows[3].as_ref().unwrap().quota.buckets[0].utilization,
        Some(0.0)
    );
    assert_eq!(
        Problem::Unsupported.code(),
        "limits_tracker_snapshot_unsupported"
    );
    assert_eq!(
        Problem::Unreadable.code(),
        "limits_tracker_snapshot_unreadable"
    );
}

#[cfg(unix)]
#[test]
fn collector_private_read_refuses_unsafe_paths_and_oversize_without_writing() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};

    let temp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(temp.path()).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    let file = dir.join("fixture.plist");
    fs::write(&file, XML).unwrap();
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read_private(&file).unwrap(), XML);
    let link = dir.join("link.plist");
    symlink(&file, &link).unwrap();
    assert_eq!(read_private(&link), Err(Problem::Unreadable));
    assert_eq!(
        read_private(&dir.join("missing.plist")),
        Err(Problem::Missing)
    );

    fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
    assert_eq!(read_private(&file), Err(Problem::Unreadable));
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o644
    );
    fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    fs::write(&file, vec![b'x'; 65_537]).unwrap();
    assert_eq!(read_private(&file), Err(Problem::Unreadable));
}

#[tokio::test]
async fn masked_tracker_collector_persists_only_display_rows_and_fails_without_restamping_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let first = parsed(CONFIG, Some(XML));
    persist(&pool, first, NOW).await.unwrap();
    let payload = crate::services::analytics::rate_limits_pg(&pool, NOW / 1_000).await;
    assert_eq!(payload.tracker_accounts.len(), 4);
    assert!(payload.providers.is_empty());
    let raw = serde_json::to_string(&payload).unwrap();
    for unexposed in [
        "sample-alpha",
        LOCAL,
        "00000000-0000-4000-8000-000000000004",
    ] {
        assert!(!raw.contains(unexposed));
    }
    assert!(!payload.tracker_accounts[0]["stale"].as_bool().unwrap());
    assert_eq!(
        persist(&pool, parsed(CONFIG, None), NOW + 120_000).await,
        Err(Problem::Missing)
    );
    let blocked = crate::services::analytics::rate_limits_pg(&pool, NOW / 1_000 + 120).await;
    assert_eq!(blocked.tracker_accounts.len(), 4);
    assert_eq!(
        blocked.tracker_accounts[0]["fetched_at"],
        payload.tracker_accounts[0]["fetched_at"]
    );
    assert_eq!(
        blocked.tracker_accounts[0]["buckets"],
        payload.tracker_accounts[0]["buckets"]
    );
    assert!(
        blocked
            .tracker_accounts
            .iter()
            .all(|row| row["stale"].as_bool() == Some(true))
    );
    pool.close().await;
    db.drop().await;
}
