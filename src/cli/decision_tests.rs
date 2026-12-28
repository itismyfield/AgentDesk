use super::*;
use serde_json::json;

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
    let other = json!({"agent_id":"asker","target":{"channel_id":"7"},"ref":"r2"});
    let cap = ask(root.path(), &other, |cap| Ok(cap.to_owned())).unwrap();
    let next = uuid::Uuid::new_v4();
    remember(root.path(), &other, &answer(next), Some(&cap)).unwrap();
    let mut sent = Vec::new();
    let pairs = ["r1", "진행했어요", "r2", "보류했어요"].map(String::from);
    let mut post = |path: &str, owner: &str, body: &Value| {
        sent.push((path.to_owned(), owner.to_owned(), body.clone()));
        Ok(())
    };
    assert!(results(root.path(), &pairs[..3], &mut post).is_err());
    results(root.path(), &pairs, post).unwrap();
    assert_eq!(
        sent,
        [
            (
                format!("/api/decisions/{id}/result"),
                asked.clone(),
                json!({"body":"진행했어요"})
            ),
            (
                format!("/api/decisions/{next}/result"),
                cap,
                json!({"body":"보류했어요"})
            )
        ]
    );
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
