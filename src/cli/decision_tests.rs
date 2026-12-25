//! The `decision` command line, and the order an ask keeps: capability on disk, then the request.
use super::*;
use serde_json::json;

#[derive(clap::Parser)]
struct Probe {
    #[command(flatten)]
    args: DecisionArgs,
}

#[test]
fn decision_cli_names_a_request_by_ref_or_id() {
    use clap::Parser;
    let parsed =
        |args: &[&str]| Probe::try_parse_from(args.iter().copied()).map(|probe| probe.args.command);
    assert!(matches!(
        parsed(&["decision", "ask", "--json-file", "-"]),
        Ok(DecisionCommand::Ask { json_file }) if json_file == "-"
    ));
    assert!(matches!(
        parsed(&["decision", "get", "7b0c8a52-3f0e-4c57-9a4e-0d0a5b6c7d8e"]),
        Ok(DecisionCommand::Get { .. })
    ));
    assert!(matches!(
        parsed(&["decision", "reply", "r1", "추가 정보"]),
        Ok(DecisionCommand::Reply { .. })
    ));
    assert!(matches!(
        parsed(&["decision", "close", "r1", "진행"]),
        Ok(DecisionCommand::Close { .. })
    ));
    assert!(parsed(&["decision", "ask"]).is_err());
}

/// The capability files under the cache, each with whether its file and directory are private.
fn cached(root: &std::path::Path) -> Vec<(String, bool)> {
    fn private(path: &std::path::Path, mode: u32) -> bool {
        #[cfg(unix)]
        let held = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        };
        #[cfg(not(unix))]
        let held = {
            let _ = path;
            mode
        };
        held == mode
    }
    let mut found = Vec::new();
    for dir in std::fs::read_dir(root.join("decision-owner")).unwrap() {
        let dir = dir.unwrap().path();
        for file in std::fs::read_dir(&dir).unwrap() {
            let file = file.unwrap().path();
            let text = std::fs::read_to_string(&file).unwrap();
            found.push((text, private(&dir, 0o700) && private(&file, 0o600)));
        }
    }
    found
}

/// The capability is on disk, private, before the request is sent; a retry of the same ask
/// presents the same one, another ask another one, and a body without its scope sends nothing.
#[test]
fn decision_ask_caches_its_capability_before_it_sends() {
    let root = tempfile::tempdir().unwrap();
    let body = |key: &str| json!({"agent_id": "asker", "target": {"channel_id": "7"}, "ref": key});
    let mut sent = Vec::new();
    for _ in 0..2 {
        let capability = ask(root.path(), &body("r1"), |capability| {
            assert_eq!(cached(root.path()), [(capability.to_string(), true)]);
            Err::<(), String>(format!("lost:{capability}"))
        });
        sent.push(capability.unwrap_err());
    }
    assert_eq!(sent[0], sent[1], "a retry presents the same capability");
    let first = sent[0].trim_start_matches("lost:").to_string();
    assert!(crate::services::discord::decisions::requester::well_formed(
        &first
    ));
    let other = ask(root.path(), &body("r2"), |capability| {
        Ok(capability.to_string())
    });
    assert_ne!(other.unwrap(), first);
    assert_eq!(cached(root.path()).len(), 2);

    let unscoped = json!({"target": {"channel_id": "7"}, "ref": "r3"});
    let refused = ask(root.path(), &unscoped, |_| Ok(()));
    assert!(refused.is_err());
    assert_eq!(
        cached(root.path()).len(),
        2,
        "no capability without a scope"
    );
}

/// A read presents the capability its request was asked under, taken from the private cache; a
/// request this host never asked is not sent at all.
#[test]
fn decision_call_presents_the_capability_its_request_was_asked_under() {
    let root = tempfile::tempdir().unwrap();
    let body = json!({"agent_id": "asker", "target": {"channel_id": "7"}, "ref": "r1"});
    let asked = ask(root.path(), &body, |capability| Ok(capability.to_string())).unwrap();
    let id = uuid::Uuid::new_v4();
    let answer = |id: uuid::Uuid| json!({"request_id": id});
    remember(root.path(), &body, &answer(id), Some(&asked)).unwrap();
    for name in [id.to_string(), "r1".to_string()] {
        let sent = owned(root.path(), &name, |path, capability| {
            Ok((path.to_string(), capability.to_string()))
        });
        assert_eq!(
            sent.unwrap(),
            (format!("/api/decisions/{id}"), asked.clone())
        );
    }
    let second = answer(uuid::Uuid::new_v4());
    remember(root.path(), &body, &second, Some(&asked)).unwrap();
    assert!(owned(root.path(), "r1", |_, _| Ok(())).is_err());
    let stranger = owned(
        root.path(),
        &uuid::Uuid::new_v4().to_string(),
        |_, _| Ok(()),
    );
    assert!(
        stranger.is_err(),
        "a request this host did not ask is not read"
    );
    assert!(remember(root.path(), &body, &json!({"ok": false}), Some(&asked)).is_err());
}

/// One channel is one scope however its id is spelled, and a name that is no id is refused
/// before any capability exists.
#[test]
fn decision_ask_scope_is_the_channel_id_not_its_spelling() {
    let root = tempfile::tempdir().unwrap();
    let body = |channel: &str| json!({"agent_id": "asker", "target": {"channel_id": channel}, "ref": "r1"});
    let send = |capability: &str| Ok::<_, String>(capability.to_string());
    let plain = ask(root.path(), &body("101"), send).unwrap();
    assert_eq!(ask(root.path(), &body("00101"), send).unwrap(), plain);
    assert!(ask(root.path(), &body("general"), send).is_err());
    assert_eq!(cached(root.path()).len(), 1);
}

/// Asks that start together for one new request all present the same capability: nobody reads
/// a capability file that is still being written.
#[test]
fn decision_asks_that_race_for_a_new_capability_agree_on_one() {
    let root = tempfile::tempdir().unwrap();
    for round in 0..64 {
        let key = format!("race-{round}");
        let body = json!({"agent_id": "asker", "target": {"channel_id": "7"}, "ref": key});
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        let racers: Vec<_> = (0..8)
            .map(|_| {
                let (start, root, body) = (start.clone(), root.path().to_path_buf(), body.clone());
                std::thread::spawn(move || {
                    start.wait();
                    ask(&root, &body, |capability| Ok(capability.to_string()))
                })
            })
            .collect();
        let cap = std::time::Duration::from_secs(30);
        let sent: Vec<Result<String, String>> = (racers.into_iter())
            .map(|racer| crate::test_support::wait::join_within(racer, cap))
            .collect();
        let first = sent[0].clone().expect("the first asker got a capability");
        assert!(
            sent.iter().all(|one| one.as_ref() == Ok(&first)),
            "{round}: {sent:?}"
        );
    }
}

#[test]
fn decision_record_only_ask_without_target_is_scoped_but_a_blank_target_is_not() {
    let root = tempfile::tempdir().unwrap();
    let body = |target: Option<serde_json::Value>, record_only: bool| {
        let mut body = json!({"agent_id": "asker", "ref": "r1", "record_only": record_only});
        if let Some(target) = target {
            body["target"] = target;
        }
        body
    };
    let sent = |body: &serde_json::Value| ask(root.path(), body, |_| Ok(())).is_ok();
    assert!(sent(&body(None, true)));
    assert!(sent(&body(Some(serde_json::Value::Null), true)));
    for refused in [
        body(Some(json!({"channel_id": " "})), true),
        body(Some(json!({})), true),
        body(None, false),
    ] {
        assert!(!sent(&refused), "{refused}");
    }
}

#[test]
fn decision_cli_reads_local_images_before_sending() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("ask.json");
    let read = || read_body(path.to_str().unwrap());
    let plain = json!({"ref": "r"});
    std::fs::write(&path, plain.to_string()).unwrap();
    assert_eq!(read().unwrap(), plain);
    let file = root.path().join("preview.png");
    let body = json!({"images":[{"file":file,"place":"context"}]});
    std::fs::write(&path, body.to_string()).unwrap();
    assert!(read().unwrap_err().contains("422"));
    std::fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
    assert_eq!(
        read().unwrap()["images"][0],
        json!({"file":"iVBORw0KGgo=","place":"context"})
    );
}
