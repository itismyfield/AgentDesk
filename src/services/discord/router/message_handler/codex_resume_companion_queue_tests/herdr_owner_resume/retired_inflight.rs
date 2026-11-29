use super::{
    CHANNEL, Fixture, Intake, LIMIT, OwnerFront, PaneLoss, PreKeyRecovery, ProviderKind, Started,
    discord, drive, json, launch_using, mpsc, periodic_retire, placed_attach, requeue_retained,
    retain_without_key, set_owner_wake_for_tests, snapshot, source_retry_drive,
};
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::discord::queue_io::input_owner::drive::Drive;
use crate::test_support::wait::{join_within, recv_within};
use poise::serenity_prelude::ChannelId;
use std::sync::{Arc, atomic::Ordering};

#[derive(Clone, Copy)]
pub(super) enum Order {
    RequeueFirst,
    CleanupFirst,
}

fn row() -> Option<InflightTurnState> {
    inflight::load_inflight_state_read_only_result(&ProviderKind::Claude, CHANNEL).unwrap()
}

fn pathful_row(nonce: &str) -> InflightTurnState {
    let row = row().expect("native prepare left the durable row");
    assert!(row.output_path.is_some());
    assert_eq!(row.hosted_execution_nonce.as_deref(), Some(nonce));
    row
}

pub(super) fn keeps_keyed_episode(fx: &Fixture, intake: &Intake, nonce: &str) {
    let prepared = pathful_row(nonce);
    periodic_retire(fx, intake);
    periodic_retire(fx, intake);
    let kept = pathful_row(nonce);
    assert_eq!(kept.turn_nonce, prepared.turn_nonce);
    assert_eq!(kept.started_at, prepared.started_at);
    assert_eq!(kept.save_generation, prepared.save_generation);
}

struct ObservedDrive {
    drive: Arc<Drive>,
    claimed: mpsc::Receiver<OwnerFront>,
    settled: mpsc::Receiver<Result<(), String>>,
    pass: mpsc::Receiver<()>,
}

fn observed_drive(intake: &Intake) -> ObservedDrive {
    let mut drive = source_retry_drive(intake);
    let unique = Arc::get_mut(&mut drive).unwrap();
    let handoff = unique.handoff.clone();
    let (claim, claimed) = mpsc::channel();
    let (finish, settled) = mpsc::channel();
    let (end, pass) = mpsc::channel();
    unique.handoff = Arc::new(move |front| {
        claim.send(front.clone()).unwrap();
        let submit = handoff(front);
        let finish = finish.clone();
        Box::pin(async move {
            let result = submit.await;
            let _ = finish.send(result.clone());
            result
        })
    });
    unique.settled = Some(Arc::new(move || {
        let _ = end.send(());
        Box::pin(async {})
    }));
    ObservedDrive {
        drive,
        claimed,
        settled,
        pass,
    }
}

fn discovery(intake: &Intake) {
    let _entered = intake.runtime.enter();
    discord::recovery_engine::herdr_reader::reconnect_restarted_herdr_with_shared(
        &intake.shared,
        &ProviderKind::Claude,
    );
}

fn assert_same_front(actual: OwnerFront, original: &OwnerFront) {
    assert_eq!(actual.0, original.0);
    assert_eq!(actual.1.message_id, original.1.message_id);
    assert_eq!(actual.1.queued_generation, original.1.queued_generation);
    assert_eq!(actual.1.text, original.1.text);
}

pub(super) fn automatic_resume(
    fx: &Fixture,
    intake: &Intake,
    original: &OwnerFront,
    nonce: &str,
    started: &Started,
    prior_sends: usize,
    order: Order,
) {
    let prepared = pathful_row(nonce);
    retain_without_key(fx, intake, original, nonce, started, false);
    periodic_retire(fx, intake);
    assert_eq!(pathful_row(nonce).turn_nonce, prepared.turn_nonce);

    if matches!(order, Order::RequeueFirst) {
        requeue_retained(intake);
        let first = observed_drive(intake);
        {
            let _entered = intake.runtime.enter();
            drive::wake(first.drive.clone());
        }
        assert_same_front(recv_within(&first.claimed, LIMIT), original);
        let refused = recv_within(&first.settled, LIMIT).unwrap_err();
        assert!(
            refused.contains("another turn's durable inflight row holds channel")
                || refused == "NotSent(\"turn_not_started\")",
            "{refused}"
        );
        recv_within(&first.pass, LIMIT);
        assert_eq!(fx.rig.sends().len(), prior_sends);
        assert_eq!(pathful_row(nonce).turn_nonce, prepared.turn_nonce);
    } else {
        discovery(intake);
        assert!(
            row().is_none(),
            "Retired recovery must unlink the no-key row"
        );
        discovery(intake);
        assert_eq!(snapshot(intake)["items"], json!([]));
        requeue_retained(intake);
    }

    let ObservedDrive {
        drive,
        claimed,
        settled,
        pass,
    } = observed_drive(intake);
    let previous = set_owner_wake_for_tests(
        ChannelId::new(CHANNEL),
        Some(Arc::new(move || drive::wake(drive.clone()))),
    );
    assert!(previous.is_some());
    let (worker, successor_nonce, successor) =
        launch_using(fx, (nonce, &started.session), false, None, |failure| {
            discovery(intake);
            assert!(
                row().is_none(),
                "Retired recovery must unlink the no-key row"
            );
            let claimed = recv_within(&claimed, LIMIT);
            assert_same_front(claimed, original);
            std::thread::spawn(move || {
                let result = recv_within(&settled, LIMIT);
                if result.is_err() {
                    let _ = failure.send(result.clone());
                }
                recv_within(&pass, LIMIT);
                result
            })
        });
    assert_ne!(successor_nonce, nonce);
    assert_ne!(successor.session, started.session);
    fx.finished.store(false, Ordering::SeqCst);
    fx.answer_after(&successor, prior_sends + 1);
    assert_eq!(join_within(worker, LIMIT), Ok(()));
    let sent = fx.rig.sends();
    assert_eq!(sent.len(), prior_sends + 3);
    assert!(
        sent[prior_sends + 1]["text"]
            .as_str()
            .unwrap()
            .contains(&original.1.text)
    );
    assert_eq!(sent[prior_sends + 2]["keys"], json!(["enter"]));
    let state = snapshot(intake);
    assert_eq!(state["items"], json!([]));
    assert_eq!(state["retained_inputs"], json!([]));
}

#[test]
fn s2b1_retired_no_key_recovers_after_foreign_row_refusal_pg() {
    placed_attach(PaneLoss::BeforeKey(PreKeyRecovery::RetiredSettlement(
        Order::RequeueFirst,
    )));
}

#[test]
fn s2b1_cached_retired_no_key_wakes_late_requeue_pg() {
    placed_attach(PaneLoss::BeforeKey(PreKeyRecovery::RetiredSettlement(
        Order::CleanupFirst,
    )));
}

#[test]
fn s2b1_retired_keyed_unconfirmed_keeps_inflight_pg() {
    placed_attach(PaneLoss::AfterKeyKeepsInflight);
}
