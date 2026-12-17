use super::*;

#[test]
fn frame_ledger_path_keeps_runtime_failures_and_isolates_test_fallbacks() {
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use ledger_path::Inputs;
    let temp = std::env::temp_dir();
    let root = temp.join("ledger-root");
    let outside = PathBuf::from("not-a-temporary-root");
    let explicit = temp.join("replay.json");
    for (inputs, root, expected) in [
        (
            Inputs::default(),
            None,
            Err("frame ledger root unavailable".to_owned()),
        ),
        (
            Inputs::default(),
            Some(outside.clone()),
            Ok(outside.join("runtime/injected_frames.json")),
        ),
        (
            Inputs::default().isolated(Some(explicit.clone())),
            Some(root.clone()),
            Ok(explicit),
        ),
        (
            Inputs::default().isolated(Some(outside.clone())),
            Some(root.clone()),
            Err("frame ledger test path outside temporary directory".to_owned()),
        ),
        (
            Inputs::default().isolated(None),
            Some(root.clone()),
            Ok(root.join("runtime/injected_frames.json")),
        ),
    ] {
        assert_eq!(inputs.resolve(|| root), expected);
    }
    let fallback = || Inputs::default().isolated(None).resolve(|| None).unwrap();
    let here = fallback();
    assert!(here.starts_with(&temp));
    assert_eq!(here.file_name().unwrap(), "injected_frames.json");
    assert_eq!(
        Inputs::default()
            .isolated(None)
            .resolve(|| Some(outside))
            .unwrap(),
        here
    );
    assert_ne!(join_within(std::thread::spawn(fallback), WAIT_CAP), here);
}

#[test]
fn checked_observation_preserves_receipts_and_logical_session() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let native = tempfile::NamedTempFile::new().unwrap();
    let logical = "AgentDesk-claude-checked-owner";
    let frame = super::super::idle("ann", "720101", "next request");
    let prompts = [frame.clone()];
    register(
        ("claude", logical, "attempt", "720101"),
        native.path(),
        0,
        &frame,
    )
    .unwrap();
    assert!(matches!(
        observed_attempt_checked("claude", logical, &prompts, None),
        Ok(ObservedAttempt::Pending)
    ));
    assert_eq!(
        receipt(
            "attempt",
            native.path(),
            0,
            "user",
            Some("native-row"),
            &frame
        ),
        Some(true)
    );
    assert!(matches!(
        observed_attempt_checked("claude", logical, &prompts, Some("native-row")),
        Ok(ObservedAttempt::Known(id)) if id == "attempt"
    ));
    assert!(matches!(
        observed_attempt_checked("claude", logical, &prompts, Some("other-row")),
        Ok(ObservedAttempt::Pending)
    ));
    for (provider, session) in [("claude", "native-session-uuid"), ("codex", logical)] {
        assert!(matches!(
            observed_attempt_checked(provider, session, &prompts, Some("native-row")),
            Ok(ObservedAttempt::None)
        ));
    }
    assert!(matches!(
        observed_attempt_checked("claude", logical, &["human input".into()], None),
        Ok(ObservedAttempt::None)
    ));
}

#[test]
fn checked_observation_distinguishes_absence_from_history_failures() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let file = path().unwrap();
    let plain = ["unmarked native input".into()];
    let injected = ["[User: ann (ID: 720101)] injected input".into()];
    assert!(matches!(
        observed_attempt_checked("claude", "logical", &plain, None),
        Ok(ObservedAttempt::None)
    ));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    for bytes in [
        b"{broken".as_slice(),
        br#"{"version":4,"live":[],"passive":[]}"#,
        br#"{"version":2,"live":7,"passive":[]}"#,
    ] {
        std::fs::write(&file, bytes).unwrap();
        for prompts in [&plain, &injected] {
            assert!(observed_attempt_checked("claude", "logical", prompts, None).is_err());
        }
        assert!(matches!(
            observed_attempt("claude", "logical", &plain, None),
            ObservedAttempt::None
        ));
        assert!(matches!(
            observed_attempt("claude", "logical", &injected, None),
            ObservedAttempt::Pending
        ));
    }
    let directory = tempfile::tempdir().unwrap();
    for unreadable in [
        Ok(directory.path().to_owned()),
        Err("history root unavailable".into()),
    ] {
        assert!(
            observed_at_checked(unreadable.clone(), "claude", "logical", &plain, None, || {})
                .is_err()
        );
        assert!(matches!(
            observed_at(unreadable.clone(), "claude", "logical", &plain, None),
            ObservedAttempt::None
        ));
        assert!(matches!(
            observed_at(unreadable, "claude", "logical", &injected, None),
            ObservedAttempt::Pending
        ));
    }
}

#[test]
fn checked_observation_materializes_only_matching_history_before_judging_rows() {
    use serde_json::{Value, json};
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("history");
    let install = |live: Value, planned: Value, passive: Value| {
        let raw =
            format!(r#"{{"version":2,"live":{live},"planned":{planned},"passive":{passive}}}"#);
        std::fs::write(&file, raw).unwrap();
    };
    let entry = |id: &str, owner: &str, text: &str, row: &str| {
        json!({"id":id, "provider":"claude", "session":owner, "path":"", "file":[0,0],
            "offset":0, "author":"7", "hash":hash(text), "body_hash":hash(text),
            "class_hash":hash(text), "header":"", "screen_prefix":"",
            "events":[{"key":format!("user:{row}"), "row":row, "kind":"user"}]})
    };
    let registration = |id: &str, owner: &str, text: &str| {
        json!({"namespace":"checked", "frame":entry(id,owner,text,""),
            "key":{"attempt":{"nonce":id, "provider":"claude","target":{"owner":owner}}}})
    };
    let bound = |id: &str, row: &str| {
        let mut e = entry(id, "owner", "same", row);
        e["registration"] = registration(id, "owner", "same");
        e
    };
    let check = |provider: &str, prompt: &str, row: &str, expected: &str, count: usize| {
        let mut materialized = 0;
        let result = observed_at_checked(
            Ok(file.clone()),
            provider,
            "owner",
            &[prompt.into()],
            Some(row),
            || materialized += 1,
        )
        .unwrap();
        let actual = match result {
            ObservedAttempt::Known(id) => id,
            ObservedAttempt::Pending => "pending".into(),
            ObservedAttempt::None => "none".into(),
        };
        assert_eq!(actual, expected, "{provider} {prompt} {row}");
        assert_eq!(materialized, count, "{provider} {prompt} {row}");
    };
    let others = (0..4000)
        .map(|n| {
            let e = entry(&format!("id{n}"), &format!("other{n}"), "same", "shared");
            json!({"state":"settled", "entry":e})
        })
        .collect();
    install(
        json!([bound("first", "shared")]),
        json!([]),
        Value::Array(others),
    );
    assert_eq!(readable(&file).unwrap().entries.len(), 4001);
    check("claude", "same", "shared", "first", 1);
    check("claude", "absent", "shared", "none", 0);
    check("codex", "same", "shared", "none", 0);
    install(
        json!([bound("new", "shared"), bound("second", "specific")]),
        json!([
            registration("p", "owner", "planned"),
            registration("x", "other", "planned")
        ]),
        json!([
            {"state":"settled","entry":entry("old","owner","same","shared")},
            {"state":"settled","entry":entry("migrated","owner","legacy","earlier")},
            {"state":"retained","entry":entry("kept","owner","same","older"), "registration":registration("kept","owner","same")},
            {"state":"retained","registration":registration("unbound","owner","waiting")},
            {"state":"abandoned","entry":entry("gone","owner","same","discarded")},
            {"state":"abandoned","registration":registration("lost","owner","not sent")}
        ]),
    );
    check("claude", "same", "shared", "new", 4);
    check("claude", "same", "specific", "second", 4);
    check("claude", "same", "older", "kept", 4);
    check("claude", "legacy", "earlier", "migrated", 1);
    check("claude", "same", "discarded", "pending", 4);
    check("claude", "planned", "unknown", "pending", 1);
    check("claude", "waiting", "unknown", "pending", 1);
    check("claude", "not sent", "unknown", "none", 0);
    check("codex", "planned", "unknown", "none", 0);
    check("codex", "waiting", "unknown", "none", 0);
    let pasted = "<pasted_content id=\"0ace\">\nsame\n</pasted_content id=\"0ace\">";
    check("claude", pasted, "shared", "new", 4);
    let registry = v2::Registry::at(file.clone());
    let second = registration("second", "owner", "same");
    v2::with_attempt(&registry, "checked", &second["key"], || {
        check("claude", "same", "shared", "pending", 0);
        check("claude", "same", "specific", "second", 0);
    })
    .unwrap();
    std::fs::write(&file, br#"{"version":2,"live":["#).unwrap();
    assert!(
        observed_at_checked(
            Ok(file.clone()),
            "claude",
            "owner",
            &["same".into()],
            Some("shared"),
            || {},
        )
        .is_err()
    );
    let v1 = json!({"entries":[
        entry("unrelated","other","same","shared"),
        entry("legacy","owner","same","shared")
    ]});
    std::fs::write(&file, v1.to_string()).unwrap();
    check("claude", "same", "shared", "legacy", 1);
}

#[test]
fn checked_observation_keeps_append_suffix_and_receipt_until_file_replacement() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("native.jsonl");
    std::fs::write(&file, "").unwrap();
    let frame = "[User: ann (ID: 7)] suffix";
    let prompt = format!("draft\n{frame}");
    let session = "append-checked";
    append::register(
        (session, "appended", "7"),
        &file,
        0,
        frame,
        "target",
        None,
        true,
    )
    .unwrap();
    let observe = |row: &str| {
        observed_attempt_checked("codex", session, std::slice::from_ref(&prompt), Some(row))
            .unwrap()
    };
    assert!(matches!(observe("row"), ObservedAttempt::Pending));
    for (provider, owner) in [("claude", session), ("codex", "other")] {
        let mut materialized = 0;
        assert!(matches!(
            observed_at_checked(
                path(),
                provider,
                owner,
                std::slice::from_ref(&prompt),
                None,
                || materialized += 1
            ),
            Ok(ObservedAttempt::None)
        ));
        assert_eq!(materialized, 0);
    }
    let record = serde_json::json!({"type":"event_msg","payload":{"type":"item_completed",
        "item":{"type":"UserMessage","id":"row","content":[{"type":"text","text":prompt}]}}});
    std::fs::write(&file, format!("{record}\n")).unwrap();
    append::bind_record(session, &file, 0, &record).unwrap();
    assert!(matches!(observe("row"), ObservedAttempt::Known(id) if id == "appended"));
    assert!(matches!(observe("other"), ObservedAttempt::Pending));
    #[cfg(unix)]
    {
        std::fs::rename(&file, dir.path().join("old")).unwrap();
        std::fs::write(&file, format!("{record}\n")).unwrap();
        assert!(matches!(observe("row"), ObservedAttempt::None));
    }
}
