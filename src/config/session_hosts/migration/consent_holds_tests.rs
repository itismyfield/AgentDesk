use super::*;
use crate::services::session_host::ServerWitness;
use crate::services::session_host::policy::consent::{
    ConsentKey, ConsentStore, IntentRef, Preview, Question,
};

fn question() -> Question {
    Question {
        key: ConsentKey {
            node: "node".into(),
            user: 501,
            socket: "/fixture/socket".into(),
            named_session: "agentdesk".into(),
            config: "/fixture/config.toml".into(),
            target: "/fixture/target.toml".into(),
        },
        preview: Preview {
            revision: 1,
            witness: ServerWitness::for_test(7),
            target_hash: [1; 32],
            chain_hash: [2; 32],
            checker_hash: [3; 32],
        },
        owner: 1,
        bot: 2,
        provider: "claude".into(),
        channel: 41,
        message: 4,
        intent: IntentRef {
            store: "mailbox".into(),
            id: "81:7".into(),
            provider: "claude".into(),
            channel: 41,
            source_message: 81,
            fifo: 7,
        },
    }
}

#[tokio::test(flavor = "current_thread")]
async fn real_consent_holds_distinguish_missing_unresolved_and_unreadable() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let directory = crate::config::runtime_root()
        .unwrap()
        .join("runtime/herdr_policy/consents");
    assert_eq!(
        ConsentHolds
            .unresolved(&BTreeSet::from([41]))
            .await
            .unwrap(),
        Vec::<u64>::new()
    );
    assert!(
        !directory.exists(),
        "read-only absence must not create consent storage"
    );
    let store = ConsentStore::new(Some(directory.clone()));
    let held = store.hold(question(), 100).unwrap().into_consent();
    assert_eq!(
        ConsentHolds
            .unresolved(&BTreeSet::from([41]))
            .await
            .unwrap(),
        vec![41]
    );
    assert!(
        ConsentHolds
            .unresolved(&BTreeSet::from([42]))
            .await
            .unwrap()
            .is_empty()
    );
    store.acknowledge_discard(&held, &held.intents[0]).unwrap();
    assert!(
        ConsentHolds
            .unresolved(&BTreeSet::from([41]))
            .await
            .unwrap()
            .is_empty()
    );
    std::fs::write(directory.join("unknown.json"), b"not json").unwrap();
    assert!(
        ConsentHolds
            .unresolved(&BTreeSet::from([41]))
            .await
            .is_err(),
        "unknown custody must never become an empty live set"
    );
}
