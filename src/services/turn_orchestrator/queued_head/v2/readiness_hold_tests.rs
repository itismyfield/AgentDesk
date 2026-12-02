use super::*;
use crate::services::turn_orchestrator::TurnAdmissionOrder;
use serde_json::json;

fn item(id: u64, author: u64) -> PendingQueueItem {
    serde_json::from_value(
        json!({"author_id":author,"message_id":id,"source_message_ids":[id],
        "channel_id":7788001,"text":format!("body {id}"),"queued_generation":1,"merge_consecutive":true}),
    )
    .unwrap()
}
fn owner(dir: &tempfile::TempDir, items: &[(u64, u64)]) -> Owner {
    let mut owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    for (id, author) in items {
        owner.enqueue_fixture(&item(*id, *author)).unwrap();
    }
    owner
}
fn queue_dir() -> tempfile::TempDir {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}
fn claim(owner: &mut Owner) -> (Front, u64) {
    let front = owner.front().unwrap();
    owner.grant_front(&front).unwrap();
    owner.claim_turn(front.1.message_id, &front).unwrap();
    (front, owner.claim_number())
}
/// The reserve a leaf makes before its first key; a refused front's claim can no longer make it.
fn reserve(owner: &mut Owner, (front, number): &(Front, u64)) -> Result<AttemptRef, String> {
    let attempt = serde_json::from_value(json!({"nonce":"n","provider":"claude",
        "target":{"host":"herdr","owner":"o","root":"/r","execution_nonce":"e"},
        "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}))
    .unwrap();
    let followers = owner.followers();
    let payload = PreparedPayload {
        frame: "f".into(),
        digest: "d".into(),
        attribution: json!({}),
        followers,
    };
    owner.reserve_claimed((front, *number), attempt, payload)
}

#[test]
fn deadline_first_refuses_the_unit_without_body_and_a_late_reserve_sends_nothing() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(1, 7), (2, 7)]);
    let claimed = claim(&mut owner);
    let hold = owner
        .hold_readiness(&claimed.0, "missing_launch", 1_000)
        .unwrap();
    assert!(
        !owner.refuse_readiness_front(&hold, 10_999).unwrap(),
        "before due"
    );
    assert!(owner.refuse_readiness_front(&hold, 11_000).unwrap());
    assert!(
        reserve(&mut owner, &claimed).is_err(),
        "no attempt, so no key"
    );
    assert!(owner.snapshot.items.is_empty() && owner.snapshot.head_injection.is_none());
    assert_eq!(owner.snapshot.refused_fronts[0].members.len(), 2);
    assert!(
        owner.blocks_claim(2, TurnAdmissionOrder::Immediate),
        "sources stay blocked"
    );
    let kept = owner.json().unwrap().to_string();
    assert!(
        !kept.contains("body 1") && !kept.contains("body 2"),
        "{kept}"
    );
}

#[test]
fn a_reserve_first_leaves_the_deadline_a_noop() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(3, 7)]);
    let claimed = claim(&mut owner);
    let hold = owner
        .hold_readiness(&claimed.0, "missing_launch", 1_000)
        .unwrap();
    reserve(&mut owner, &claimed).unwrap();
    assert!(!owner.refuse_readiness_front(&hold, 11_000).unwrap());
    owner.tick(11_000).unwrap();
    assert!(owner.snapshot.refused_fronts.is_empty());
    assert!(
        owner.snapshot.head_injection.is_some(),
        "the leaf settles its own attempt"
    );
}

#[test]
fn an_old_deadline_never_refuses_a_new_front_or_generation() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(4, 7), (5, 8)]);
    let hold = owner.hold_readiness(&owner.front().unwrap(), "missing_launch", 1_000);
    let hold = hold.unwrap();
    let mut regenerated = hold.clone();
    regenerated.identity.queued_generation += 1;
    assert!(!owner.refuse_readiness_front(&regenerated, 11_000).unwrap());
    let claimed = claim(&mut owner);
    let key = reserve(&mut owner, &claimed).unwrap();
    drop(owner.arm(&key, 1).unwrap());
    owner.settle(&key, true, 2).unwrap();
    assert!(!owner.refuse_readiness_front(&hold, 11_000).unwrap());
    owner.tick(11_000).unwrap();
    assert_eq!(owner.snapshot.items[0].message_id, 5);
    assert!(owner.snapshot.refused_fronts.is_empty() && owner.snapshot.readiness_holds.is_empty());
}

#[test]
fn the_first_due_survives_rehold_restart_and_a_clock_set_back_then_tells_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(6, 7)]);
    let front = owner.front().unwrap();
    let hold = owner
        .hold_readiness(&front, "missing_launch", 1_000)
        .unwrap();
    assert_eq!(
        owner.hold_readiness(&front, "composer_unavailable", 9_000),
        Ok(hold.clone())
    );
    drop(owner);
    let mut owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    assert_eq!(
        (owner.front_hold(), owner.settle_due()),
        (Some(&hold), Some(11_000))
    );
    owner.tick(10_999).unwrap();
    assert_eq!(owner.snapshot.items.len(), 1);
    owner.tick(999).unwrap();
    assert!(
        owner.snapshot.items.is_empty(),
        "a clock set back never renews the due"
    );
    let identity = owner.snapshot.refused_fronts[0].input.identity.clone();
    owner.attemptless_notice_enqueued(identity.clone()).unwrap();
    owner.attemptless_notice_enqueued(identity).unwrap();
    assert!(owner.snapshot.refused_fronts[0].notice.enqueued);
}

#[test]
fn a_reserved_leaf_starts_its_first_key_only_before_the_original_due() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (start, started) in [(11_000, false), (10_999, true)] {
        let dir = queue_dir();
        let mut owner = owner(&dir, &[(7, 7)]);
        let claimed = claim(&mut owner);
        owner
            .hold_readiness(&claimed.0, "missing_launch", 1_000)
            .unwrap();
        let key = reserve(&mut owner, &claimed).unwrap();
        drop(owner.arm_bootstrap(&key, 2_000).unwrap());
        assert_eq!(
            owner.payload_started(&key, start).is_ok(),
            started,
            "at {start}"
        );
        owner.tick(11_000).unwrap();
        assert!(
            owner.snapshot.refused_fronts.is_empty(),
            "the leaf owns its attempt"
        );
    }
}

#[test]
fn identity_hold_survives_adoption_and_allows_a_new_readiness_deadline() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(5, 7)]);
    let front = owner.front().unwrap();
    let now = super::super::origin::now_ms();
    let old = owner
        .hold_readiness(&front, "busy_readiness_unproven", now)
        .unwrap();
    let mut stale = front.clone();
    stale.1.queued_generation += 1;
    assert!(owner.hold_identity(&stale, "identity", now + 5).is_err());
    assert_eq!(owner.settle_due(), Some(old.due_at_ms));

    let identity = owner.hold_identity(&front, "identity", now + 5).unwrap();
    assert_eq!(identity.identity_held_at_ms, Some(now + 5));
    assert_eq!(identity.due_at_ms, now + 5 + 10_000);
    let again = owner.hold_identity(&front, "identity", now + 9).unwrap();
    assert_eq!(again, identity, "a later identity hold keeps its due");
    let repeated = owner
        .hold_readiness(&front, "composer_unavailable", now + 9)
        .unwrap();
    assert_eq!(repeated, identity);
    assert!(!owner.refuse_readiness_front(&old, old.due_at_ms).unwrap());
    drop(owner);

    let mut owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    assert_eq!(owner.settle_due(), Some(identity.due_at_ms));
    owner.tick(old.due_at_ms).unwrap();
    assert!(is_front(&owner.front().unwrap(), &front));
    assert!(owner.snapshot.refused_fronts.is_empty());

    owner.finish_identity_hold(&front).unwrap();
    let next = owner
        .hold_readiness(&front, "composer_unavailable", old.due_at_ms)
        .unwrap();
    assert!(next.identity_held_at_ms.is_none());
    assert_eq!(owner.settle_due(), Some(old.due_at_ms + 10_000));
    assert_eq!(next.cause, "composer_unavailable");
}

#[test]
fn an_identity_hold_no_ready_read_ends_is_refused_unsent_at_its_due() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(6, 7)]);
    let front = owner.front().unwrap();
    let hold = owner.hold_identity(&front, "identity", 1_000).unwrap();
    assert_eq!(owner.settle_due(), Some(11_000));
    owner.tick(10_999).unwrap();
    assert!(is_front(&owner.front().unwrap(), &front));
    owner.tick(11_000).unwrap();
    assert!(owner.front().is_none());
    let refused = &owner.snapshot.refused_fronts;
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].input.identity, hold.identity);
    assert_eq!(refused[0].reason, "readiness_deadline: identity");
    assert!(owner.snapshot.readiness_holds.is_empty());
}

#[test]
fn a_legacy_readiness_hold_without_members_can_only_refuse_its_front() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(8, 7), (9, 7)]);
    owner
        .hold_readiness(&owner.front().unwrap(), "idle_evidence_pending", 1_000)
        .unwrap();
    let mut old = owner.json().unwrap();
    old["readiness_holds"][0]
        .as_object_mut()
        .unwrap()
        .remove("members")
        .unwrap();
    owner.commit(serde_json::from_value(old).unwrap()).unwrap();
    drop(owner);

    let mut recovered = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    assert_eq!(recovered.settle_due(), Some(11_000));
    assert!(recovered.followers().is_empty());
    recovered.tick(11_000).unwrap();
    assert_eq!(recovered.front().unwrap().1.message_id, 9);
    assert_eq!(recovered.snapshot.refused_fronts[0].members.len(), 1);
}

// Under the staged policy the 10-minute cap counts from the original's first hold across a restart
// and a later grant; there the unit is retained unsent with one notice. Off, the 10 s due refuses.
#[test]
fn a_staged_hold_retains_its_front_at_the_ten_minute_cap() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let left = |o: &Owner| {
        let s = &o.snapshot;
        (
            s.items.len(),
            s.refused_fronts.len(),
            s.retained_inputs.len(),
        )
    };
    for (channel, on) in [(8_459_241_u64, true), (8_459_242, false)] {
        let _switch = on.then(|| force_pre_key_hold_for_test(channel));
        let dir = queue_dir();
        let mut owner = owner(&dir, &[]);
        let mut original = item(41, 7);
        original.channel_id = Some(channel);
        owner.enqueue_fixture(&original).unwrap();
        let front = owner.front().unwrap();
        let hold = owner.hold_readiness(&front, "missing_launch", 1_000);
        assert_eq!(hold.unwrap().due_at_ms, if on { 601_000 } else { 11_000 });
        if on {
            let identity = owner.hold_identity(&front, "identity", 5_000).unwrap();
            let clock = (identity.started_at_ms, identity.identity_held_at_ms);
            assert_eq!(clock, (1_000, Some(5_000)), "one clock for the original");
            owner.finish_identity_hold(&front).unwrap();
        }
        for now in [11_000, 32_000, 121_000] {
            owner.tick(now).unwrap();
        }
        if !on {
            assert_eq!(left(&owner), (0, 1, 0));
            continue;
        }
        drop(owner);
        let mut owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
        let claimed = claim(&mut owner);
        owner.open_episode(&claimed.0, 300_000);
        owner.keep_episode(&claimed.0, 300_000).unwrap();
        owner.tick(600_999).unwrap();
        assert_eq!(
            (left(&owner), owner.deadline_due()),
            ((1, 0, 0), Some(601_000))
        );
        owner.tick(601_000).unwrap();
        assert_eq!(left(&owner), (0, 0, 1));
        assert!(
            reserve(&mut owner, &claimed).is_err(),
            "no key after the cap"
        );
        let kept = owner.snapshot.retained_inputs[0].clone();
        assert!(
            matches!(&kept.reason, RetainedReason::Rejected { reason, .. }
            if reason == "readiness_cap: identity")
        );
        assert!(kept.input.attempt.is_none() && !kept.notice.enqueued);
        owner
            .attemptless_notice_enqueued(kept.input.identity)
            .unwrap();
        assert!(
            owner.snapshot.retained_inputs[0].notice.enqueued,
            "told once"
        );
    }
}

#[test]
fn enabling_the_policy_uses_the_cap_from_the_existing_hold_start() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_256;
    let dir = queue_dir();
    let (mut owner, front) = held_owner(&dir, channel, 58);
    assert_eq!(owner.deadline_due(), Some(11_000));

    let _switch = force_pre_key_hold_for_test(channel);
    owner.tick(11_000).unwrap();
    assert!(owner.front().is_some_and(|now| is_front(&now, &front)));
    assert_eq!(owner.deadline_due(), Some(601_000));
    owner.tick(600_999).unwrap();
    assert!(owner.snapshot.retained_inputs.is_empty());
    owner.tick(601_000).unwrap();
    owner.tick(601_001).unwrap();
    assert!(owner.front().is_none());
    assert!(owner.snapshot.refused_fronts.is_empty());
    assert_eq!(owner.snapshot.retained_inputs.len(), 1);
}

// A live turn read ends the episode: twenty minutes behind it the front, a person's or a
// machine's (its execution context stored as `admit_synthetic` stores it), is neither told nor
// retained; an unproven read after the turn opens a fresh 10-minute clock, and the grant delivers.
#[test]
fn a_front_behind_a_long_turn_is_delivered_untold_and_unretained() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_255;
    let _switch = force_pre_key_hold_for_test(channel);
    let routine = json!({"origin":"headless","source":"routine","metadata":{"routine_id":"r"}});
    for (id, execution) in [(57, None), (SYNTHETIC_KEY_BASE + 57, Some(routine))] {
        let dir = queue_dir();
        let mut owner = owner(&dir, &[]);
        let mut original = item(id, 7);
        original.channel_id = Some(channel);
        match execution {
            Some(execution) => {
                let ticket = Ticket::new("routine-57").unwrap();
                assert!(
                    owner
                        .admit_with_context(&original, ticket, execution)
                        .is_ok()
                );
            }
            None => drop(owner.enqueue_fixture(&original).unwrap()),
        }
        let front = owner.front().unwrap();
        owner
            .hold_readiness(&front, "idle_evidence_pending", 1_000)
            .unwrap();
        owner.end_episode_for_turn(&front).unwrap();
        for now in [31_000, 601_000, 1_201_000] {
            owner.tick(now).unwrap();
            assert_eq!(owner.claim_hold_notice(now).unwrap(), None, "{id} {now}");
        }
        assert_eq!(owner.snapshot.items.len(), 1, "{id}");
        let claimed = claim(&mut owner);
        owner.open_episode(&claimed.0, 1_201_000);
        owner.keep_episode(&claimed.0, 1_201_000).unwrap();
        assert_eq!(owner.deadline_due(), Some(1_801_000), "{id}: a fresh cap");
        let key = reserve(&mut owner, &claimed).unwrap();
        drop(owner.arm_bootstrap(&key, 1_201_000).unwrap());
        owner.payload_started(&key, 1_201_000).unwrap();
        owner.approve_first_key(&key, &|| 1_201_000).unwrap();
        owner.settle(&key, true, 1_201_001).unwrap();
        let s = &owner.snapshot;
        let left = (s.items.len(), s.retained_inputs.len(), s.hold_notices.len());
        assert_eq!(left, (0, 0, 0), "{id}");
    }
}

fn held_owner(dir: &tempfile::TempDir, channel: u64, id: u64) -> (Owner, Front) {
    let mut owner = owner(dir, &[]);
    let mut original = item(id, 7);
    original.channel_id = Some(channel);
    owner.enqueue_fixture(&original).unwrap();
    let front = owner.front().unwrap();
    owner
        .hold_readiness(&front, "idle_evidence_pending", 1_000)
        .unwrap();
    (owner, front)
}

fn notice_of(owner: &Owner) -> HoldNotice {
    owner.snapshot.hold_notices[0].clone()
}

// The due walks 30 s, claim + 15 s, 2 min, none; an open request retries under one nonce,
// a finished stage leaving a past one is due at once, and a re-adopt resends the same one.
#[test]
fn the_owner_due_names_the_pending_retry_or_the_next_unclaimed_stage() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_251;
    let _switch = force_pre_key_hold_for_test(channel);
    let dir = queue_dir();
    let (mut owner, _) = held_owner(&dir, channel, 51);
    assert_eq!(owner.settle_due(), Some(31_000), "30 s, not the 10 s due");
    assert_eq!(owner.claim_hold_notice(30_999).unwrap(), None);
    assert_eq!(
        owner.claim_hold_notice(500).unwrap(),
        None,
        "clock gone back"
    );

    let first = owner.claim_hold_notice(31_000).unwrap().unwrap();
    assert_eq!(
        (first.stage, first.edit, first.reply_to),
        (1, None, Some(51))
    );
    assert_eq!(first.semantic_id(), "1000:1");
    assert_eq!(
        owner.settle_due(),
        Some(46_000),
        "claim + 15 s, never the claim time"
    );
    assert_eq!(
        owner.claim_hold_notice(31_000).unwrap(),
        None,
        "claimed once"
    );
    owner.tick(31_000).unwrap();
    assert_eq!(owner.claim_hold_notice(45_999).unwrap(), None);

    // Re-adopted after the claim: the same request, under the same nonce, at its retry due.
    drop(owner);
    let mut owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    assert_eq!(owner.settle_due(), Some(46_000));
    let again = owner.claim_hold_notice(46_000).unwrap().unwrap();
    assert_eq!(again, first, "same stage, episode and message");
    assert_eq!(again.correlation_id(), first.correlation_id());
    assert_eq!(
        (notice_of(&owner).tries, owner.settle_due()),
        (1, Some(61_000))
    );

    // A request still open at 2 min keeps stage 2 waiting: its retry is the due.
    assert_eq!(
        owner.claim_hold_notice(125_000).unwrap(),
        Some(first.clone())
    );
    assert_eq!(notice_of(&owner).stage, 1);
    assert_eq!(owner.settle_due(), Some(145_000));
    // The answer ends the stage; stage 2, already past, is due at once and edits the message.
    assert!(owner.finish_hold_notice(&first, Some(900)).unwrap());
    assert!(
        !owner.finish_hold_notice(&first, Some(901)).unwrap(),
        "late answer"
    );
    assert_eq!(owner.settle_due(), Some(121_000));
    let second = owner.claim_hold_notice(125_000).unwrap().unwrap();
    assert_eq!((second.stage, second.edit), (2, Some(900)));
    assert_eq!(owner.settle_due(), Some(140_000));
    assert!(owner.finish_hold_notice(&second, None).unwrap());
    assert_eq!(
        owner.settle_due(),
        Some(601_000),
        "both stages told: only the cap"
    );
    for now in [200_000, 661_000] {
        assert_eq!(owner.claim_hold_notice(now).unwrap(), None);
    }
    let kept = notice_of(&owner);
    assert_eq!(
        (kept.stage, kept.pending, kept.message_id),
        (2, None, Some(900))
    );

    // Backoff after repeats: 15 s floor, doubling from 5 s, 60 s cap.
    let dir = queue_dir();
    let (mut owner, _) = held_owner(&dir, channel, 52);
    owner.claim_hold_notice(31_000).unwrap().unwrap();
    let mut at = 46_000;
    for wait in [15_000, 20_000, 40_000, 60_000, 60_000] {
        owner.claim_hold_notice(at).unwrap().unwrap();
        assert_eq!(owner.settle_due(), Some(at + wait));
        at += wait;
    }
}

// The grant's start times a first attempt before any hold exists, and its reserve keeps it; an
// armed head, a machine's original and a delivered one owe no notice.
#[test]
fn the_owner_due_times_a_first_attempt_from_its_grant() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_252;
    let _switch = force_pre_key_hold_for_test(channel);
    let dir = queue_dir();
    let mut owner = owner(&dir, &[]);
    let mut original = item(53, 7);
    original.channel_id = Some(channel);
    owner.enqueue_fixture(&original).unwrap();
    assert_eq!(owner.settle_due(), None, "no grant, no hold");
    let claimed = claim(&mut owner);
    owner.open_episode(&claimed.0, 2_000);
    assert_eq!(owner.settle_due(), Some(32_000));
    let key = reserve(&mut owner, &claimed).unwrap();
    assert_eq!(owner.front_hold(), None);
    assert_eq!(
        owner.settle_due(),
        Some(32_000),
        "the reserved head keeps its grant's clock"
    );
    let told = owner.claim_hold_notice(32_000).unwrap().unwrap();
    assert_eq!((told.stage, told.cause.as_str()), (1, "first_attempt"));
    drop(owner.arm_bootstrap(&key, 33_000).unwrap());
    assert_eq!(
        owner.claim_hold_notice(200_000).unwrap(),
        None,
        "armed: past any key"
    );
    owner.payload_started(&key, 33_000).unwrap();
    owner.approve_first_key(&key, &|| 33_000).unwrap();
    owner.settle(&key, true, 33_001).unwrap();
    let left = (
        owner.snapshot.readiness_holds.len(),
        owner.snapshot.hold_notices.len(),
    );
    assert_eq!(left, (0, 0), "both leave with the delivered original");

    let dir = queue_dir();
    let (mut owner, _) = held_owner(&dir, channel, 54);
    let digest = owner.snapshot.queued_digest(0).unwrap();
    let routine = json!({"origin":"headless","source":"routine","metadata":{"routine_id":"r"}});
    owner.snapshot.admission_binds.push(AdmissionBind {
        receipt: "routine".into(),
        at: BindAt::Queued {
            index: 0,
            item: digest,
        },
        context: Some(AdmissionContext {
            original: None,
            execution: Some(routine),
        }),
    });
    assert_eq!(
        owner.settle_due(),
        Some(601_000),
        "a machine's original: only the cap"
    );
    assert_eq!(owner.claim_hold_notice(200_000).unwrap(), None);
}

// Off, the default, no notice is due or claimed and the snapshot keeps no notice state.
#[test]
fn delay_notices_stay_off_by_default() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let (mut owner, _) = held_owner(&dir, 8_459_253, 55);
    assert_eq!(owner.settle_due(), Some(11_000));
    for now in [31_000, 121_000] {
        assert_eq!(owner.claim_hold_notice(now).unwrap(), None);
    }
    assert!(owner.json().unwrap()["hold_notices"].is_null());
}

// An older binary reads a snapshot with notice state and drops it; this one reads its file as none.
#[test]
fn a_previous_reader_ignores_hold_notices() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    use crate::services::turn_orchestrator::queued_head::v2_types::previous_v2;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_254;
    let _switch = force_pre_key_hold_for_test(channel);
    let dir = queue_dir();
    let (mut owner, _) = held_owner(&dir, channel, 56);
    owner.claim_hold_notice(31_000).unwrap().unwrap();
    let written = std::fs::read(dir.path().join("q.json")).unwrap();
    let kept: serde_json::Value = serde_json::from_slice(&written).unwrap();
    assert_eq!(kept["hold_notices"][0]["pending"], 1);
    let old: previous_v2::SnapshotV2 = serde_json::from_slice(&written).unwrap();
    let mut rewritten = serde_json::to_value(&old).unwrap();
    assert!(
        rewritten["hold_notices"].is_null(),
        "the older binary drops it"
    );
    rewritten["items"] = kept["items"].clone();
    let read: SnapshotV2 = serde_json::from_value(rewritten).unwrap();
    assert!(read.hold_notices.is_empty());
}
