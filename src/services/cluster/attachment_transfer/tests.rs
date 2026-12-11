use super::*;

fn identity() -> AttachmentMessageIdentity {
    AttachmentMessageIdentity {
        provider: "discord".to_string(),
        channel_id: "111222333".to_string(),
        user_msg_id: "444555666".to_string(),
    }
}

/// A well-formed entry: the digest matches `bytes`.
fn entry(filename: &str, bytes: Vec<u8>) -> AttachmentEntryV1 {
    AttachmentEntryV1 {
        filename: filename.to_string(),
        sha256: attachment_sha256_hex(&bytes),
        bytes,
    }
}

/// A bundle whose declared source count matches the entries it carries.
fn bundle(entries: Vec<AttachmentEntryV1>) -> AttachmentBundleV1 {
    AttachmentBundleV1 {
        version: ATTACHMENT_BUNDLE_V1,
        identity: identity(),
        source_attachment_count: entries.len() as u32,
        entries,
    }
}

#[test]
fn bundle_roundtrip_preserves_order_and_binary() {
    // A PNG header with embedded NULs, an all-byte-values blob, and a 0-byte
    // file: the three shapes a naive text-oriented envelope would corrupt.
    let png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x00, 0x1a, 0x0a, 0x00];
    let blob: Vec<u8> = (0..=u8::MAX).collect();
    let entries = vec![
        entry("photo.png", png.clone()),
        entry("payload.bin", blob.clone()),
        entry("empty.bin", Vec::new()),
    ];

    let encoded = serde_json::to_string(&bundle(entries.clone())).expect("serialize bundle");
    let decoded: AttachmentBundleV1 = serde_json::from_str(&encoded).expect("deserialize bundle");
    assert_eq!(decoded, bundle(entries));

    let validated = validate_attachment_bundle_v1(decoded, &identity())
        .expect("round-tripped bundle validates");
    let got = validated.as_bundle();
    assert_eq!(got.identity, identity());
    assert_eq!(got.source_attachment_count, 3);
    let names: Vec<&str> = got.entries.iter().map(|e| e.filename.as_str()).collect();
    assert_eq!(names, ["photo.png", "payload.bin", "empty.bin"]);
    assert_eq!(got.entries[0].bytes, png);
    assert_eq!(got.entries[1].bytes, blob);
    assert!(got.entries[2].bytes.is_empty());
}

#[test]
fn bundle_rejects_corrupted_bytes_and_unknown_version() {
    // A single flipped bit keeps every length and count intact, so only the
    // digest can catch it.
    let mut corrupted = bundle(vec![entry("a.bin", vec![1, 2, 3, 4])]);
    corrupted.entries[0].bytes[2] ^= 0x01;
    assert_eq!(
        validate_attachment_bundle_v1(corrupted, &identity()),
        Err(AttachmentBundleError::HashMismatch),
    );

    for version in [0u16, 2, 9] {
        let mut wrong = bundle(vec![entry("photo.png", vec![1, 2, 3])]);
        wrong.version = version;
        assert_eq!(
            validate_attachment_bundle_v1(wrong, &identity()),
            Err(AttachmentBundleError::UnsupportedVersion),
        );
    }
}
