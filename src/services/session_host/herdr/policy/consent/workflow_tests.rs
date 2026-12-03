use super::*;
use crate::services::session_host::herdr::contract::ServerWitness;

fn question(id: &str) -> Question {
    let mut witness = ServerWitness::for_test(7);
    witness.socket = "/fixture/socket".into();
    Question {
        key: ConsentKey {
            node: "one".into(),
            user: 501,
            socket: "/fixture/socket".into(),
            named_session: "agentdesk".into(),
            config: "/home/config.toml".into(),
            target: "/actual/config.toml".into(),
        },
        preview: Preview {
            revision: 1,
            witness,
            target_hash: [1; 32],
            chain_hash: [2; 32],
            checker_hash: [3; 32],
        },
        owner: 1,
        bot: 2,
        provider: "claude".into(),
        channel: 3,
        message: 0,
        intent: super::super::IntentRef {
            store: "queue".into(),
            id: id.into(),
            provider: "claude".into(),
            channel: 3,
            source_message: if id == "first" { 9 } else { 10 },
            fifo: if id == "first" { 10 } else { 11 },
        },
    }
}

fn current(consent: &Consent) -> Current {
    Current {
        owner: Some(consent.owner),
        bot: consent.bot,
        provider: consent.provider.clone(),
        channel: consent.channel,
        message: consent.message,
        nonce: consent.nonce.clone(),
        key: consent.key.clone(),
        preview: consent.preview.clone(),
        local_node: consent.key.node.clone(),
    }
}

fn bound(store: &ConsentStore) -> Consent {
    let reserved = Workflow(store)
        .hold(question("first"), 100, Request::ExplicitLaunch)
        .unwrap();
    assert_eq!(reserved.effect, Effect::SendCard);
    Workflow(store)
        .bind(&reserved.consent, &current(&reserved.consent), 40)
        .unwrap()
        .consent
}

fn result(success: bool) -> ApplyResult {
    ApplyResult {
        before: Some([1; 32]),
        after: success.then_some([4; 32]),
        backup: Some("/backup/config".into()),
        detail: None,
    }
}

#[test]
fn workflow_owner_and_current_binding_are_required_before_apply_or_release() {
    let root = tempfile::tempdir().unwrap();
    let store = ConsentStore::new(Some(root.path().join("consents")));
    let bound = bound(&store);
    assert!(
        Workflow(&store)
            .decide(&bound, &current(&bound), 2, true, 110)
            .is_err(),
        "workflow_owner_only_contract"
    );
    for field in 0..19 {
        let mut changed = current(&bound);
        match field {
            0 => changed.owner = None,
            1 => changed.owner = Some(2),
            2 => changed.bot += 1,
            3 => changed.provider = "codex".into(),
            4 => changed.channel += 1,
            5 => changed.message += 1,
            6 => changed.nonce.push('x'),
            7 => changed.key.node.push('x'),
            8 => changed.key.user += 1,
            9 => changed.key.socket.push("other"),
            10 => changed.key.named_session.push('x'),
            11 => changed.key.config.push("other"),
            12 => changed.key.target.push("other"),
            13 => changed.preview.revision += 1,
            14 => changed.preview.witness.pid += 1,
            15 => changed.preview.target_hash[0] ^= 1,
            16 => changed.preview.chain_hash[0] ^= 1,
            17 => changed.preview.checker_hash[0] ^= 1,
            _ => changed.local_node.push('x'),
        }
        assert!(
            Workflow(&store)
                .decide(&bound, &changed, 1, true, 110)
                .is_err(),
            "workflow_current_identity_and_preview_contract: {field}"
        );
        assert_eq!(
            store.load(&bound.key).unwrap().unwrap().state,
            State::Pending
        );
    }
}

#[test]
fn workflow_racing_owner_decisions_emit_one_apply_and_one_stored_result() {
    let root = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(ConsentStore::new(Some(root.path().join("consents"))));
    let bound = bound(&store);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let threads = [true, false]
        .into_iter()
        .map(|yes| {
            let store = store.clone();
            let bound = bound.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                Workflow(&store).decide(&bound, &current(&bound), 1, yes, 110)
            })
        })
        .collect::<Vec<_>>();
    barrier.wait();
    let transitions = threads
        .into_iter()
        .map(|thread| thread.join().unwrap().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        transitions
            .iter()
            .filter(|t| t.effect == Effect::ShowResult)
            .count(),
        1,
        "workflow_racing_duplicate_only_shows_result_contract"
    );
    let applied = transitions
        .iter()
        .filter(|t| t.effect == Effect::Apply)
        .count();
    let denied = transitions
        .iter()
        .filter(|t| t.effect == Effect::KeepHeld)
        .count();
    assert_eq!(
        applied + denied,
        1,
        "workflow_racing_first_decision_is_unique_contract"
    );
    assert!(
        transitions
            .iter()
            .all(|t| t.consent.intents == bound.intents)
    );
}

#[test]
fn workflow_retry_requires_current_owner_and_node_and_invalidates_old_buttons() {
    let root = tempfile::tempdir().unwrap();
    let store = ConsentStore::new(Some(root.path().join("consents")));
    let bound = bound(&store);
    let denied = Workflow(&store)
        .decide(&bound, &current(&bound), 1, false, 110)
        .unwrap();
    for (actor, owner, node) in [
        (2, Some(1), "one"),
        (1, None, "one"),
        (1, Some(2), "one"),
        (1, Some(1), "other"),
    ] {
        assert!(
            Workflow(&store)
                .retry(question("second"), actor, owner, node, 120)
                .is_err(),
            "workflow_retry_owner_and_node_contract"
        );
    }
    let retry = Workflow(&store)
        .retry(question("second"), 1, Some(1), "one", 120)
        .unwrap();
    assert_eq!(retry.effect, Effect::SendCard);
    assert_ne!(retry.consent.nonce, denied.consent.nonce);
    assert!(
        Workflow(&store)
            .decide(&bound, &current(&bound), 1, true, 121)
            .is_err(),
        "workflow_retry_invalidates_old_card_contract"
    );
    assert_eq!(
        retry
            .consent
            .intents
            .iter()
            .map(|i| (&*i.id, i.fifo))
            .collect::<Vec<_>>(),
        [("first", 10), ("second", 11)]
    );
}

#[test]
fn workflow_interruption_cas_never_overwrites_a_receipt_or_new_generation() {
    let root = tempfile::tempdir().unwrap();
    let store = ConsentStore::new(Some(root.path().join("consents")));
    let bound = bound(&store);
    let accepted = Workflow(&store)
        .decide(&bound, &current(&bound), 1, true, 110)
        .unwrap()
        .consent;
    let applied = store.record_apply(&accepted, result(true)).unwrap();
    assert!(
        store.interrupt_accepted(&accepted, result(false)).is_err(),
        "workflow_interruption_never_overwrites_receipt_contract"
    );
    assert_eq!(store.load(&bound.key).unwrap().unwrap(), applied);
    let mut changed = question("second");
    changed.preview.revision += 1;
    let retry = Workflow(&store)
        .retry(changed, 1, Some(1), "one", 120)
        .unwrap()
        .consent;
    assert!(
        store.interrupt_accepted(&accepted, result(false)).is_err(),
        "workflow_interruption_cas_rejects_old_generation_contract"
    );
    assert_eq!(store.load(&bound.key).unwrap().unwrap(), retry);
}
