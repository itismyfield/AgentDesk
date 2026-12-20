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

fn primary_row(f: &Fixture) -> inflight::InflightTurnState {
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
    row
}

async fn start_primary(f: &Fixture) -> Arc<CancelToken> {
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let mut row = primary_row(f);
    if f.key.attempt.target.host == "herdr" {
        row.hosted_execution_nonce = Some(f.nonce.clone());
    } else {
        row.session_id = None;
        row.output_path = None;
        row.input_fifo_path = Some(f.path.with_extension("fifo").display().to_string());
    }
    inflight::save_inflight_state_create_new(&row).unwrap();
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        episode.turn_nonce.clone(),
    )));
    f.mailbox()
        .restore_active_turn(
            actor.clone(),
            poise::serenity_prelude::UserId::new(7),
            episode.user_message_id.into(),
        )
        .await;
    f.shared.restart.global_active.store(1, Ordering::SeqCst);
    actor
}

#[tokio::test]
async fn native_projection_protects_only_its_execution_from_clear_and_archive() {
    use inflight::{GuardedClearOutcome, InflightTurnIdentity};
    for (host, binding, protected) in [
        ("tmux", "tmux", true),
        ("tmux", "unbound", true),
        ("herdr", "herdr", true),
        ("tmux", "foreign", false),
        ("tmux", "moved", false),
        ("tmux", "herdr", false),
        ("herdr", "tmux", false),
    ] {
        let root = crate::config::TestRuntimeRootGuard::new();
        let f = Fixture::for_host(root, None, host).await;
        let mut row = primary_row(&f);
        row.session_key = Some(format!("{}/test-host:recorded", f.id.namespace));
        match binding {
            "unbound" => {}
            "herdr" => row.hosted_execution_nonce = Some(f.nonce.clone()),
            "foreign" => row.tmux_execution_nonce = Some(uuid::Uuid::new_v4().simple().to_string()),
            _ => {
                row.tmux_execution_nonce = Some(f.nonce.clone());
                if binding == "moved" {
                    row.tmux_session_name = Some("other-pane".into());
                }
            }
        }
        for archive in [false, true] {
            if !archive || !protected {
                inflight::save_inflight_state_create_new(&row).unwrap();
            }
            let current = || {
                inflight::load_inflight_state_read_only_result(
                    &ProviderKind::Claude,
                    row.channel_id,
                )
                .unwrap()
            };
            let saved = current().unwrap();
            let result = if archive {
                inflight::archive_inflight_state_if_matches_identity_generation(
                    &ProviderKind::Claude,
                    saved.channel_id,
                    &InflightTurnIdentity::from_state(&saved),
                    &saved.updated_at,
                    saved.save_generation,
                    "native-execution",
                )
            } else {
                inflight::clear_inflight_state_for_snapshot(&ProviderKind::Claude, &saved)
            };
            assert_eq!(
                result,
                if protected {
                    GuardedClearOutcome::IoError
                } else {
                    GuardedClearOutcome::Cleared
                },
                "{host} {binding} archive={archive}"
            );
            assert_eq!(current().is_some(), protected);
        }
    }
}

#[tokio::test]
async fn tmux_cancel_retires_only_the_execution_pinned_before_the_first_key_pg() {
    use crate::services::discord::turn_finalizer::{
        TurnKey, native_control::cancel_owned, native_effects::NativeEffectPorts,
        native_prepare::prepare_channel_input,
    };

    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::for_host(root, Some(pool.clone()), "tmux").await;
    let actor = start_primary(&f).await;
    let episode = f.ticket.owning_episode.as_ref().unwrap();
    let channel = f.ticket.channel_id;
    let key = TurnKey::new(
        ChannelId::new(channel),
        episode.user_message_id,
        episode.generation,
    )
    .with_episode_nonce(actor.turn_nonce());
    let prepare = || {
        prepare_channel_input(
            &f.shared,
            key,
            Some(&actor),
            &f.id.namespace,
            &f.ticket,
            &f.owner,
        )
    };
    let marker = session_host::session_temp_path(&f.logical, "spawn_nonce");
    std::fs::write(&marker, uuid::Uuid::new_v4().simple().to_string()).unwrap();
    assert!(prepare().await.is_err());
    std::fs::write(marker, &f.nonce).unwrap();
    let current =
        || inflight::load_inflight_state_read_only_result(&ProviderKind::Claude, channel).unwrap();
    let before = current().unwrap();
    prepare().await.unwrap();
    f.keyed().await;
    let mut ready = before.clone();
    ready.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui);
    ready.output_path = Some(f.path.display().to_string());
    ready.input_fifo_path = None;
    ready.last_offset = 512;
    assert_eq!(
        inflight::stamp_runtime_handoff_if_matches_identity(
            (&before, &mut ready),
            &inflight::InflightTurnIdentity::from_state(&before),
            "test::runtime_ready",
        ),
        inflight::GuardedSaveOutcome::Saved
    );
    let row = current().unwrap();
    assert_eq!(
        row.session_id.as_deref(),
        f.ticket.key["attempt"]["source"]["expected_session_id"].as_str()
    );
    assert_eq!(row.tmux_execution_nonce.as_deref(), Some(f.nonce.as_str()));
    assert_eq!(row.last_offset, 512);
    assert!(row.input_fifo_path.is_none());
    let mut foreign = row.clone();
    foreign.tmux_execution_nonce = Some(uuid::Uuid::new_v4().simple().to_string());
    assert!(cancel_owned(&f.owner, &f.id, &foreign).await.is_err());
    let mut other_host = row.clone();
    other_host.hosted_execution_nonce = other_host.tmux_execution_nonce.take();
    assert!(cancel_owned(&f.owner, &f.id, &other_host).await.is_err());
    let mut moved = row.clone();
    moved.tmux_session_name = Some("another-pane".into());
    assert!(cancel_owned(&f.owner, &f.id, &moved).await.is_err());
    assert!(current().is_some());
    assert!(f.mailbox().snapshot().await.cancel_token.is_some());

    cancel_owned(&f.owner, &f.id, &row).await.unwrap();
    let effects = NativeEffectPorts::new(&f.shared);
    assert!(
        await_within(effects.drive(&f.owner, &f.id), WAIT_CAP)
            .await
            .unwrap()
    );
    assert!(current().is_none());
    assert!(f.mailbox().snapshot().await.cancel_token.is_none());
    pool.close().await;
    db.drop().await;
}

async fn key_and_bind(order: Order) {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::for_host(root, Some(pool.clone()), "herdr").await;
    f.pin().await;
    start_primary(&f).await;
    let channel = f.ticket.channel_id;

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
