use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::claude_tui::owner_input;
use crate::services::discord::inflight;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::atomic::Ordering,
};

#[derive(Clone, Copy)]
enum Order {
    KeyFirst,
    BindFirst,
    BindFromPendingRead,
}

async fn key_and_bind(order: Order) {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::with_pool(root, Some(pool.clone())).await;
    f.pin().await;
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let channel = f.ticket.channel_id;
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        episode.user_message_id,
        episode.user_message_id,
        "cold request".into(),
        f.ticket.key["attempt"]["source"]["expected_session_id"]
            .as_str()
            .map(str::to_owned),
        Some(f.logical.clone()),
        Some(f.path.display().to_string()),
        None,
        0,
    );
    row.born_generation = episode.generation;
    row.turn_nonce = Some(episode.turn_nonce.clone());
    row.hosted_execution_nonce = Some(f.nonce.clone());
    inflight::save_inflight_state(&row).unwrap();
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        episode.turn_nonce.clone(),
    )));
    f.mailbox()
        .restore_active_turn(
            actor,
            poise::serenity_prelude::UserId::new(7),
            episode.user_message_id.into(),
        )
        .await;
    f.shared.restart.global_active.store(1, Ordering::SeqCst);

    let staged = if matches!(order, Order::BindFromPendingRead) {
        f.transcript();
        let source = f.stage().await;
        assert!(matches!(f.phase().await, AttemptPhase::Planned { .. }));
        assert!(f.saved().await.source.is_none());
        Some(source)
    } else {
        if matches!(order, Order::BindFirst) {
            f.transcript();
            f.bind().await.unwrap();
            assert!(matches!(f.phase().await, AttemptPhase::Bound { .. }));
        }
        None
    };

    f.keyed().await;
    assert!(f.phase().await.may_have_sent());
    let rig = HerdrRig::start();
    let socket = rig.socket().to_path_buf();
    let mut target = f.ticket.key["attempt"]["target"].clone();
    target["_attempt"] = f.ticket.key.clone();
    let key = tokio::task::spawn_blocking(move || {
        let (_, proof) = owner_input::capture_scope(
            "claude".into(),
            target,
            channel,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || {
                let mut pane = UnixStream::connect(socket).unwrap();
                pane.set_read_timeout(Some(WAIT_CAP)).unwrap();
                owner_input::keyed();
                writeln!(
                    pane,
                    "{}",
                    json!({"id":"first-key","method":"pane.send_keys",
                        "params":{"pane_id":PANE,"keys":["enter"]}})
                )
                .unwrap();
                let mut reply = String::new();
                BufReader::new(pane).read_line(&mut reply).unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&reply).unwrap()["id"],
                    "first-key"
                );
            },
        );
        assert!(proof.is_none());
    });
    await_within(key, WAIT_CAP).await.unwrap();
    assert_eq!(rig.sends().len(), 1);

    match order {
        Order::KeyFirst => {
            assert!(f.saved().await.source.is_none());
            f.transcript();
            f.bind().await.unwrap();
        }
        Order::BindFirst => {}
        Order::BindFromPendingRead => {
            f.bind().await.unwrap();
            assert_eq!(f.saved().await.source, staged);
        }
    }
    f.assert_bound().await;
    let committed = f.saved().await;
    assert!(matches!(f.phase().await, AttemptPhase::Keyed { .. }));
    finish_with_o(&f).await;
    assert_eq!(f.saved().await.source, committed.source);
    assert_eq!(rig.sends().len(), 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn native_8148_coldsource_any_key_and_bind_preserve_custody_in_both_orders_pg() {
    key_and_bind(Order::KeyFirst).await;
    key_and_bind(Order::BindFirst).await;
}

#[tokio::test]
async fn native_8148_coldsource_bind_after_settlement_read_keeps_any_key_pg() {
    key_and_bind(Order::BindFromPendingRead).await;
}

#[tokio::test]
async fn native_8148_coldsource_key_witnesses_pin_identity_and_preserve_exclusivity() {
    let f = Fixture::new().await;
    f.pin().await;
    f.transcript();
    let selected = f.stage().await;
    let mut bound = f.ticket.clone();
    bound.source = Some(selected);
    let mut wrong_channel = bound.clone();
    wrong_channel.channel_id += 1;
    let mut wrong_episode = bound.clone();
    wrong_episode.owning_episode.as_mut().unwrap().generation += 1;
    let mut wrong_extra = bound.clone();
    wrong_extra.extra.insert("foreign".into(), json!(true));
    let mut wrong_source = bound.clone();
    wrong_source.source.as_mut().unwrap().offset += 1;
    f.mailbox()
        .v2_request(move |slot| {
            let queue = slot.as_ref().unwrap();
            assert!(queue.source_binding(&bound)?.is_some());
            for wrong in [wrong_channel, wrong_episode, wrong_extra, wrong_source] {
                assert!(queue.source_binding(&wrong).is_err());
            }
            Ok(())
        })
        .await
        .unwrap();

    let prove = |attempt: serde_json::Value, channel| {
        let mut target = f.ticket.key["attempt"]["target"].clone();
        target["_attempt"] = attempt;
        owner_input::capture_scope(
            "claude".into(),
            target,
            channel,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || owner_input::vetoed("fixture withheld before key"),
        )
        .1
        .unwrap()
    };
    let mut wrong_attempt = f.ticket.key.clone();
    wrong_attempt["attempt"]["nonce"] = json!("foreign");
    let mut owner = f.owner.lock().await;
    let mut wrong_id = f.id.clone();
    wrong_id.namespace = "claude/foreign".into();
    let before = owner.settlement().revision();
    assert!(owner.authorize_first_key(&wrong_id).await.is_err());
    for proof in [
        prove(wrong_attempt, f.ticket.channel_id),
        prove(f.ticket.key.clone(), f.ticket.channel_id + 1),
    ] {
        assert!(owner.confirm_no_first_key(&f.id, &proof).await.is_err());
    }
    assert_eq!(owner.settlement().revision(), before);
    let proof = prove(f.ticket.key.clone(), f.ticket.channel_id);
    owner.confirm_no_first_key(&f.id, &proof).await.unwrap();
    assert!(owner.authorize_first_key(&f.id).await.is_err());
    assert!(matches!(
        owner.settlement().attempt(&f.id).unwrap().phase,
        AttemptPhase::NotSent { .. }
    ));
}
