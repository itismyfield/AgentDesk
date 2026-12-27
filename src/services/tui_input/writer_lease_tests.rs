use crate::services::claude_tui::owner_input;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn hosted_scope<R>(
    logical: &str,
    root: &str,
    pins: Arc<std::sync::Mutex<Vec<String>>>,
    run: impl FnOnce() -> R,
) -> R {
    owner_input::with_scope(
        "claude".into(),
        serde_json::json!({"host":"herdr_core","owner":logical,"root":root,"execution_nonce":"h1"}),
        742703,
        Arc::new(|_| Ok(())),
        Arc::new(move |_, key| {
            pins.lock().unwrap().push(key);
            Ok(())
        }),
        Arc::new(|_| Ok(())),
        run,
    )
}

fn hosted_write(physical: &str, sent: &AtomicUsize) -> Result<(), String> {
    super::content("herdr_core", physical, || {
        sent.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[test]
fn hosted_owner_writes_only_its_bound_physical_pane() {
    let pins = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sent = AtomicUsize::new(0);
    hosted_scope(
        "AgentDesk-claude-lazy",
        "/sock/lazy",
        Arc::default(),
        || {
            assert_eq!(hosted_write("/sock/lazy#w1-1", &sent), Ok(()));
            assert!(
                hosted_write("/sock/lazy#w1-2", &sent).is_err(),
                "first write bound"
            );
            assert!(owner_input::bind_writer("/sock/lazy#w1-2").is_err());
        },
    );
    hosted_scope(
        "AgentDesk-claude-logical",
        "/sock/only",
        pins.clone(),
        || {
            owner_input::bind_writer("/sock/only#w1-1").unwrap();
            assert!(owner_input::bind_writer("/sock/only#w1-2").is_err());
            assert_eq!(hosted_write("/sock/only#w1-1", &sent), Ok(()));
            assert!(
                hosted_write("/sock/only#w1-2", &sent).is_err(),
                "foreign pane"
            );
            assert!(
                hosted_write("/sock/other#w1-1", &sent).is_err(),
                "foreign socket"
            );
            assert!(
                hosted_write("AgentDesk-claude-logical", &sent).is_err(),
                "the logical name is no pane"
            );
        },
    );
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    assert_eq!(*pins.lock().unwrap(), ["herdr_core:/sock/only#w1-1"]);
}

#[test]
fn hosted_physical_panes_serialize_only_themselves() {
    let (held, release) = (
        Arc::new(std::sync::Barrier::new(2)),
        Arc::new(std::sync::Barrier::new(2)),
    );
    let (h, r) = (held.clone(), release.clone());
    let holder = std::thread::spawn(move || {
        let sent = AtomicUsize::new(0);
        hosted_scope("logical-a", "/sock/a", Arc::default(), || {
            owner_input::bind_writer("/sock/a#w1-1").unwrap();
            let wrote = hosted_write("/sock/a#w1-1", &sent);
            h.wait();
            r.wait();
            wrote
        })
    });
    held.wait();
    let sent = AtomicUsize::new(0);
    let other = |logical: &str, root: &str, physical: &str| {
        hosted_scope(logical, root, Arc::default(), || {
            owner_input::bind_writer(physical).unwrap();
            hosted_write(physical, &sent)
        })
    };
    assert!(
        other("logical-b", "/sock/a", "/sock/a#w1-1").is_err(),
        "same pane"
    );
    assert_eq!(other("logical-c", "/sock/a", "/sock/a#w1-2"), Ok(()));
    assert_eq!(other("logical-d", "/sock/b", "/sock/b#w1-1"), Ok(()));
    release.wait();
    assert_eq!(holder.join().unwrap(), Ok(()));
    assert_eq!(
        other("logical-b", "/sock/a", "/sock/a#w1-1"),
        Ok(()),
        "released"
    );
    assert_eq!(sent.load(Ordering::SeqCst), 3);
}
