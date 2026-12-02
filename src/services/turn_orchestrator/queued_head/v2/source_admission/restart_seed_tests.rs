use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;
use serde_json::json;

const SEED: u64 = (1 << 63) | 8128;

fn person(id: u64) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":8128,
        "source_message_ids":[id],"queued_generation":5,"text":format!("waiting {id}")}))
    .unwrap()
}

fn seed(id: u64) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":1,"author_is_bot":true,"message_id":id,
        "channel_id":8128,"source_message_ids":[id],"queued_generation":5,
        "text":"안녕하세요. 세션 재시작 완료."}))
    .unwrap()
}

fn context(operation: &str) -> serde_json::Value {
    json!({"origin":"headless","source":SOURCE,"request_owner":1,
        "metadata":{"restart_seed":{"operation":operation,"target_nonce":"old","dispatch":null}}})
}

fn owner(channel: u64) -> Owner {
    let path = super::super::super::super::pending_queue_file_path(
        &ProviderKind::Claude,
        "restart-seed",
        ChannelId::new(channel),
    )
    .unwrap();
    Owner::adopt(path, format!("scope-{channel}")).unwrap()
}

fn admit(owner: &mut Owner, id: u64, ticket: &str) -> Result<Admitted, AdmitError> {
    owner.admit_with_context(&seed(id), Ticket::new(ticket).unwrap(), context(ticket))
}

fn waiting(owner: &mut Owner, id: u64) {
    let ticket = Ticket::new(&format!("person-{id}")).unwrap();
    let admitted = Custody::with_ticket(&person(id), ticket).advance(owner);
    assert_eq!(admitted, Ok(Admitted::Queued));
}

fn order(owner: &Owner) -> Vec<u64> {
    owner.snapshot.items.iter().map(|i| i.message_id).collect()
}

fn attempt() -> AttemptIdentity {
    AttemptIdentity {
        nonce: "nonce".into(),
        provider: "claude".into(),
        target: TargetIdentity {
            host: "herdr".into(),
            owner: "owner".into(),
            root: "/test".into(),
            execution_nonce: "old".into(),
        },
        source: AttemptSource::PreSource {
            expected_session_id: None,
            expected_transcript: None,
            binding_watermark: None,
        },
    }
}

fn payload() -> PreparedPayload {
    PreparedPayload {
        frame: "frame".into(),
        digest: "digest".into(),
        attribution: json!({}),
        followers: Vec::new(),
    }
}

fn claim(owner: &mut Owner) -> (Front, u64) {
    let front = owner.front().unwrap();
    owner.grant_front(&front).unwrap();
    owner.claim_turn(front.1.message_id, &front).unwrap();
    (front, owner.claim_number())
}

/// A successor record or stop settlement whose claim or greeting is gone changes nothing: the
/// cancelled greeting stays gone and the next restart's greeting keeps only its own record.
#[test]
fn stale_successor_callback_does_not_revive_withdrawn_seed() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner(81287);
    waiting(&mut owner, 1);
    assert_eq!(admit(&mut owner, SEED, "restart-a"), Ok(Admitted::Queued));
    let (front, number) = claim(&mut owner);
    let stop = || SeedStopAuthority::Claimed {
        front: front.clone(),
        number,
    };
    assert_eq!(owner.cancel_seed_not_sent(stop()), Ok(()));
    let after = owner.json().unwrap();
    assert!(
        owner
            .record_seed_successor((&front, number), "late")
            .is_err()
    );
    assert_eq!(
        owner.json().unwrap(),
        after,
        "the cancelled greeting stays gone"
    );
    assert_eq!(
        admit(&mut owner, SEED + 1, "restart-b"),
        Ok(Admitted::Queued)
    );
    let (next, current) = claim(&mut owner);
    assert!(
        owner
            .record_seed_successor((&front, number), "late")
            .is_err()
    );
    assert!(owner.cancel_seed_not_sent(stop()).is_err());
    assert_eq!(order(&owner), [SEED + 1, 1]);
    assert_eq!(
        owner.record_seed_successor((&next, current), "mine"),
        Ok(())
    );
    let json = owner.json().unwrap();
    let binds = json["admission_binds"].as_array().unwrap();
    let seed = binds.iter().find(|b| b["at"]["index"] == 0).unwrap();
    let recorded = &seed["context"]["execution"]["metadata"]["restart_seed"]["successor_nonce"];
    assert_eq!(recorded, "mine");
}
