use super::hold_notice::HoldNoticeAnswer;
use super::*;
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
/// Reserves a claimed front before its first key.
fn reserve(owner: &mut Owner, (front, number): &(Front, u64)) -> Result<AttemptRef, String> {
    owner
        .reserve_claimed((front, *number), attempt(), payload(owner.followers()))
        .map_err(String::from)
}

fn attempt() -> AttemptIdentity {
    serde_json::from_value(json!({"nonce":"n","provider":"claude",
        "target":{"host":"herdr","owner":"o","root":"/r","execution_nonce":"e"},
        "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}))
    .unwrap()
}

fn payload(followers: Vec<PendingQueueItem>) -> PreparedPayload {
    PreparedPayload {
        frame: "f".into(),
        digest: "d".into(),
        attribution: json!({}),
        followers,
    }
}

#[test]
fn queued_head_refusal_preserves_claim() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut current = owner(&dir, &[(6, 7), (7, 7)]);
    let (front, number) = claim(&mut current);
    let snapshot = current.json().unwrap();
    let followers = current.followers();
    assert_eq!(followers.len(), 1);

    for case in 0..4 {
        let stale = (&front, number - 1);
        let refused = match case {
            0 => current
                .reserve_claimed(stale, attempt(), payload(followers.clone()))
                .map(drop),
            1 => current
                .reserve_claimed((&front, number), attempt(), payload(vec![item(8, 7)]))
                .map(drop),
            2 => current.complete_claimed_locally(stale, followers.len()),
            _ => current.fail_claimed_locally(stale, followers.len()),
        }
        .unwrap_err();
        assert!(matches!(refused, BeforeEffect::FrontChanged));
        assert_eq!(String::from(refused), "NotSent(\"front_not_granted\")");
        assert_eq!(current.json().unwrap(), snapshot);
        assert!(current.claimed(front.1.message_id, &front));
        assert_eq!(current.claim_number(), number);
    }

    current.snapshot.effort_restart = Some(effort_restart::EffortRestart {
        operation: "restart".into(),
        native_session: "session".into(),
        interrupted_episode: None,
        desired_revision: 0,
        ready: false,
        continuation: Some(effort_restart::Continuation {
            ticket: "continuation".into(),
            original: item(9, 7),
            submitted: false,
        }),
        cancelled: false,
        cut: None,
    });
    let refusal = current
        .reserve_typed(attempt(), payload(followers.clone()))
        .unwrap_err();
    assert!(matches!(refusal, BeforeEffect::EffortContinuationBarrier));
    assert_eq!(
        String::from(refusal),
        "NotSent(\"effort_continuation_barrier\")"
    );
    current.snapshot.effort_restart = None;
    assert_eq!(current.json().unwrap(), snapshot);
    assert!(
        current
            .reserve_claimed((&front, number), attempt(), payload(followers))
            .is_ok()
    );
}

#[test]
fn a_stored_file_with_the_dropped_handoff_key_loads_and_starts_its_input() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let current = owner(&dir, &[(6, 7)]);
    let mut stored = current.json().unwrap();
    stored["unfinished_handoff"] = json!({
        "id": "handoff", "logical": "o", "session_key": "session",
        "original": sources::identity(&current.snapshot.items[0]),
        "pin": null, "ended": false, "failures": 0, "notice_acked": false,
    });
    drop(current);
    std::fs::write(dir.path().join("q.json"), stored.to_string()).unwrap();

    let mut restored = owner(&dir, &[]);
    assert_eq!(restored.snapshot.items.len(), 1);
    let front = claim(&mut restored);
    reserve(&mut restored, &front).unwrap();
    let saved = std::fs::read_to_string(dir.path().join("q.json")).unwrap();
    assert!(!saved.contains("unfinished_handoff"));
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
    let refused: Vec<_> = owner.snapshot.closed.refusals().collect();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].input.identity, hold.identity);
    assert_eq!(refused[0].reason, "readiness_deadline: identity");
    let later = 11_000 + 86_400_000;
    owner.tick(later).unwrap();
    assert!(owner.holds(6));
    owner.attemptless_notice_enqueued(hold.identity).unwrap();
    owner.tick(later).unwrap();
    assert!(!owner.holds(6));
    assert!(
        owner
            .snapshot
            .items
            .iter()
            .all(|item| item.entry.readiness.is_none())
    );
}

#[test]
fn automatic_readiness_refusal_owes_failure_without_resend_notice() {
    use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let routine = json!({"origin":"routine","source":"routine","routine_id":"routine-1",
        "run_id":"run-1","metadata":{"routine_id":"routine-1","routine_run_id":"run-1"}});
    let wake_watch = json!({"origin":"headless","source":"wake-watch",
        "metadata":{"human_input":{"origin_id":"wake-1"}}});
    let unknown = json!({"origin":"headless","metadata":{"human_input":{"origin_id":"unknown-1"}}});
    for (context, expected_origin, owed_notices) in [
        (Some(routine), Some("run-1"), 0),
        (Some(wake_watch), Some("wake-1"), 0),
        (None, None, 1),
        (Some(unknown), Some("unknown-1"), 0),
    ] {
        let dir = queue_dir();
        let mut owner = owner(&dir, &[]);
        let ticket = || Ticket::new("readiness-expiry").unwrap();
        let mut original = item(85, 7);
        if let Some(context) = context {
            original = item(SYNTHETIC_KEY_BASE + 85, 7);
            original.author_is_bot = true;
            owner
                .admit_with_context(&original, ticket(), context)
                .unwrap();
        } else {
            owner.enqueue_fixture(&original).unwrap();
        }
        let front = owner.front().unwrap();
        let hold = owner
            .hold_readiness(&front, "missing_launch", 1_000)
            .unwrap();
        owner.tick(hold.due_at_ms).unwrap();
        drop(owner);
        let owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
        assert!(owner.front().is_none());

        let refused: Vec<_> = owner.snapshot.closed.refusals().collect();
        assert_eq!(refused.len(), 1);
        assert_eq!(
            refused
                .iter()
                .filter(|entry| !entry.notice.enqueued)
                .count(),
            owed_notices
        );
        let owed = owner.owed_drops();
        assert_eq!(owed.len(), usize::from(expected_origin.is_some()));
        if let Some(origin) = expected_origin {
            assert_eq!(owed[0].origins, [origin]);
            assert_eq!(owed[0].outcome, TerminalOutcome::Failed);
            assert_eq!(owed[0].message_id, original.message_id);
            assert!(owed[0].retained_reason.is_none());
        }
        if expected_origin == Some("run-1") {
            let saved = &owner.snapshot.routine_withdrawals[&ticket().receipt(&original)];
            assert!(saved.rejection.is_some());
        }
    }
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
    assert_eq!(
        recovered
            .snapshot
            .closed
            .refusals()
            .next()
            .unwrap()
            .members
            .len(),
        1
    );
}

#[test]
fn a_staged_hold_retains_its_front_at_the_ten_minute_cap() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let left = |o: &Owner| {
        let s = &o.snapshot;
        (
            s.items.len(),
            s.closed.refusals().count(),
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
        owner.keep_pre_reserve_episode(&claimed.0).unwrap();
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

fn start_refused_after_restart(dir: &tempfile::TempDir, channel: u64, until: u64) -> Owner {
    let mut before = owner(dir, &[]);
    let mut original = item(91, 7);
    original.channel_id = Some(channel);
    before.enqueue_fixture(&original).unwrap();
    let front = before.front().unwrap();
    before
        .hold_readiness(&front, "idle_evidence_pending", 1_000)
        .unwrap();
    drop(before);

    let mut owner = owner(dir, &[]);
    owner.boot_tick(900_000).unwrap();
    for now in (901_000..=until).step_by(10_000) {
        let Some(front) = owner.front() else { break };
        owner.grant_front(&front).unwrap();
        owner.open_episode(&front, now);
        owner.hold_refused_start(&front).unwrap();
        owner.tick(now).unwrap();
    }
    owner
}

#[test]
fn an_overdue_input_outlasts_the_writer_boot_after_a_restart_and_is_delivered() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_304;
    let _switch = force_pre_key_hold_for_test(channel);
    let dir = queue_dir();
    let mut owner = start_refused_after_restart(&dir, channel, 911_000);
    deliver(&mut owner, 912_000);
    let after = &owner.snapshot;
    assert_eq!((after.items.len(), after.retained_inputs.len()), (0, 0));
}

#[test]
fn an_overdue_input_whose_start_stays_refused_after_a_restart_is_retained() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_305;
    let _switch = force_pre_key_hold_for_test(channel);
    let dir = queue_dir();
    let owner = start_refused_after_restart(&dir, channel, 1_502_000);
    let after = &owner.snapshot;
    assert_eq!((after.items.len(), after.retained_inputs.len()), (0, 1));
}

#[test]
fn enabling_the_policy_uses_the_cap_from_the_existing_hold_start() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_256;
    let dir = queue_dir();
    let mut owner = owner(&dir, &[]);
    let mut original = item(58, 7);
    original.channel_id = Some(channel);
    owner.enqueue_fixture(&original).unwrap();
    let front = owner.front().unwrap();
    owner
        .hold_readiness(&front, "idle_evidence_pending", 1_000)
        .unwrap();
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
    assert!(owner.snapshot.closed.refusals().next().is_none());
    assert_eq!(owner.snapshot.retained_inputs.len(), 1);
}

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
        owner.keep_pre_reserve_episode(&claimed.0).unwrap();
        assert_eq!(owner.deadline_due(), Some(1_801_000), "{id}: a fresh cap");
        let key = reserve(&mut owner, &claimed).unwrap();
        drop(owner.arm_bootstrap(&key, 1_201_000).unwrap());
        owner.payload_started(&key, 1_201_000).unwrap();
        owner.approve_first_key(&key, &|| 1_201_000).unwrap();
        owner.settle(&key, true, 1_201_001).unwrap();
        let s = &owner.snapshot;
        let left = (s.items.len(), s.retained_inputs.len());
        assert_eq!(left, (0, 0), "{id}");
        assert!(owner.json().unwrap().get("hold_notices").is_none());
    }
}

/// Every grant of a held front with no stored hold restarted the episode clock, so the
/// in-flight 30 s post's answer was refused and each retry posted a new message.
#[test]
fn regrants_of_one_held_original_post_its_notice_once_and_edit_it() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_301;
    let _switch = force_pre_key_hold_for_test(channel);
    let dir = queue_dir();
    let mut owner = owner(&dir, &[]);
    let mut original = item(61, 7);
    original.channel_id = Some(channel);
    owner.enqueue_fixture(&original).unwrap();
    let front = owner.front().unwrap();
    let regrant = |owner: &mut Owner, now: u64| {
        owner.grant_front(&front).unwrap();
        owner.open_episode(&front, now);
    };
    regrant(&mut owner, 0);
    let mut requests = vec![];
    for now in (30_000..=300_000).step_by(10_000) {
        if now == 60_000 {
            drop(owner);
            owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
        }
        regrant(&mut owner, now - 1_000);
        let Some(request) = owner.claim_hold_notice(now).unwrap() else {
            continue;
        };
        regrant(&mut owner, now + 1);
        let posted = request.edit.is_none().then_some(9_001);
        assert!(
            owner
                .finish_hold_notice(&request, HoldNoticeAnswer::Sent(posted))
                .unwrap(),
            "{now}"
        );
        requests.push((now, request.stage, request.edit, request.semantic_id()));
    }
    let expected = vec![
        (30_000, 1, None, "0:1".to_string()),
        (120_000, 2, Some(9_001), "0:2".to_string()),
    ];
    assert_eq!(requests, expected, "one post, then edits of it");
    let (front, number) = claim(&mut owner);
    owner.complete_claimed_locally((&front, number), 0).unwrap();
    let edit = owner
        .claim_hold_notice(301_000)
        .unwrap()
        .expect("delivery edit");
    assert!(edit.delivered);
    assert_eq!(edit.edit, Some(9_001));
}

/// Delivers the owner's front unit at `now` through its exact attempt.
fn deliver(owner: &mut Owner, now: u64) {
    deliver_through(owner, now, Fault::None);
}

/// Delivers as `deliver`; under `fault` the settle's commit stays unconfirmed until a recovery.
fn deliver_through(owner: &mut Owner, now: u64, fault: Fault) {
    let claimed = claim(owner);
    owner.open_episode(&claimed.0, now);
    let key = reserve(owner, &claimed).unwrap();
    drop(owner.arm_bootstrap(&key, now).unwrap());
    owner.payload_started(&key, now).unwrap();
    owner.approve_first_key(&key, &|| now).unwrap();
    owner.fault = fault;
    let settled = owner.settle(&key, true, now);
    owner.fault = Fault::None;
    if fault == Fault::None {
        settled.unwrap();
    } else {
        assert!(settled.is_err(), "unconfirmed settle");
        owner.recover().unwrap();
    }
}

/// A held original's 30 s post, answered before its episode ended (40 s) or after (32 s), keeps
/// one message: the wait that starts again edits it at 2 min of its own start, never re-posts.
#[test]
fn a_later_episode_times_its_notice_from_its_own_start() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_303;
    let _switch = force_pre_key_hold_for_test(channel);
    type EditedNotice = (u64, u8, Option<u64>);
    type ResumedEpisodeCase = (bool, u64, u64, &'static [EditedNotice]);
    // (answered before the end, ended at, restarted at, the claims after the restart)
    let rows: [ResumedEpisodeCase; 2] = [
        (true, 40_000, 150_000, &[(270_000, 2, Some(9_003))]),
        (false, 32_000, 36_000, &[(156_000, 2, Some(9_003))]),
    ];
    for (row, (answered, ended, restarted, expected)) in rows.into_iter().enumerate() {
        let dir = queue_dir();
        let mut owner = owner(&dir, &[]);
        let mut original = item(81, 7);
        original.channel_id = Some(channel);
        owner.enqueue_fixture(&original).unwrap();
        let front = owner.front().unwrap();
        owner
            .hold_readiness(&front, "idle_evidence_pending", 0)
            .unwrap();
        let posted = owner.claim_hold_notice(30_000).unwrap().expect("30 s post");
        if answered {
            assert!(
                owner
                    .finish_hold_notice(&posted, HoldNoticeAnswer::Sent(Some(9_003)))
                    .unwrap()
            );
        }
        owner.end_episode_for_turn(&front).unwrap();
        assert!(ended < restarted);
        owner.grant_front(&front).unwrap();
        owner.open_episode(&front, restarted);
        owner.keep_pre_reserve_episode(&front).unwrap();
        if !answered {
            let late = owner
                .finish_hold_notice(&posted, HoldNoticeAnswer::Sent(Some(9_003)))
                .unwrap();
            assert!(late, "row {row}: the late answer keeps its message");
        }
        let mut claimed = vec![];
        for now in (restarted..=restarted + 130_000).step_by(1_000) {
            if let Some(request) = owner.claim_hold_notice(now).unwrap() {
                claimed.push((now, request.stage, request.edit));
            }
        }
        assert_eq!(claimed, expected, "row {row}");
    }
}

/// A restart's cold first input posts no readiness notice for 60 s (ready within it tells nothing);
/// a session that delivered here, or a first-time adoption, keeps 30 s.
#[test]
fn a_cold_first_input_waits_the_grace_before_its_hold_notice() {
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_459_302;
    let _switch = force_pre_key_hold_for_test(channel);
    type ClaimedNotice = (u64, u8);
    type FirstInputCase = (
        bool,
        Option<Fault>,
        Option<u64>,
        &'static [u64],
        &'static [ClaimedNotice],
    );
    let rows: [FirstInputCase; 5] = [
        (
            true,
            None,
            Some(59_000),
            &[30_000, 59_999, 60_000, 130_000],
            &[],
        ),
        (true, None, None, &[30_000, 59_999, 60_000], &[(60_000, 1)]),
        (true, Some(Fault::None), None, &[30_000], &[(30_000, 1)]),
        (true, Some(Fault::Sync), None, &[30_000], &[(30_000, 1)]),
        (false, None, None, &[30_000], &[(30_000, 1)]),
    ];
    for (row, (restarted, first_settle_fault, ready, claims, stages)) in
        rows.into_iter().enumerate()
    {
        let dir = queue_dir();
        let mut owner = owner(&dir, &[]);
        if restarted {
            drop(owner);
            owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
        }
        let mut original = item(71, 7);
        original.channel_id = Some(channel);
        if let Some(fault) = first_settle_fault {
            let mut earlier = item(70, 7);
            earlier.channel_id = Some(channel);
            owner.enqueue_fixture(&earlier).unwrap();
            deliver_through(&mut owner, 0, fault);
        }
        owner.enqueue_fixture(&original).unwrap();
        let front = owner.front().unwrap();
        owner.grant_front(&front).unwrap();
        owner.open_episode(&front, 0);
        let mut claimed = vec![];
        for now in claims {
            if ready.is_some_and(|at| at <= *now) && owner.front().is_some() {
                deliver(&mut owner, ready.unwrap());
            }
            if let Some(request) = owner.claim_hold_notice(*now).unwrap() {
                claimed.push((*now, request.stage));
            }
        }
        assert_eq!(claimed, stages, "row {row}");
    }
}

#[test]
fn native_custody_and_settlement_survive_expiry_until_acknowledged() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut live = owner(&dir, &[(6, 7)]);
    let key = live.reserve(attempt(), payload(Vec::new())).unwrap();
    drop(live.arm(&key, 0).unwrap());
    let originals = std::slice::from_ref(&key.identity);
    live.retain_native_custody(&key, originals).unwrap();
    let day = 86_400_000;
    live.tick(day).unwrap();
    live.settle_native(&key, originals, day).unwrap();
    drop(live);
    let mut restored = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    restored.tick(2 * day).unwrap();
    restored.settle_native(&key, originals, 2 * day).unwrap();
    assert!(restored.holds(6));
    restored.ack_native_terminal(&key, originals).unwrap();
    restored.tick(2 * day).unwrap();
    assert!(!restored.holds(6));
    drop(restored);
    drop(dir);
    drop(root);
}
