use super::*;
use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, cleanup, custody};
use crate::services::discord::runtime_bootstrap::owner_execution;
use crate::services::tui_o::shadow::{UnitKey, UnitKind};
use crate::services::tui_o::writer::{
    deliver::{ChannelWriter, Step},
    pieces::{Derived, PieceWork},
    reply_anchor::ReplyRef,
};

async fn ready(channel: u64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !host::channel_accepts(channel) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("writer did not admit the next input");
}

async fn move_on_input(f: &Fixture, parent: u64, revision: i64, target: &str) -> i64 {
    use crate::db::channel_home_preferences as homes;
    let provider = f.shared.provider.as_str();
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let policy = OwnerIdentity::new(provider, &parent.to_string());
    assert!(matches!(
        homes::write(pool, &policy, revision, uuid::Uuid::new_v4(), Some(target))
            .await
            .unwrap(),
        homes::WriteOutcome::Applied(_)
    ));
    let id = OwnerIdentity::new(provider, &f.channel.to_string());
    let old = if target == "mac-a" { "peer" } else { "mac-a" };
    let mut payload =
        output::tests::payload(id.raw_channel_id(), &(90101 + revision).to_string(), target);
    payload.provider = provider.into();
    let pending = custody::stage(
        pool,
        custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation: Some(revision),
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(
        cleanup::request(pool, &id, (old, revision), pending, target, 12)
            .await
            .unwrap()
    );
    let due = cleanup::due(pool, provider, old).await.unwrap();
    let claim = cleanup::claim(pool, &due[0]).await.unwrap().unwrap();
    assert!(
        cleanup::respond(pool, &claim, cleanup::Response::Ended)
            .await
            .unwrap()
    );
    assert!(
        custody::promote(
            pool,
            pending,
            target,
            Some((old, revision)),
            custody::SwitchReadiness::NormalEnd
        )
        .await
        .unwrap()
    );
    pending
}

pub(super) async fn returns(f: &mut Fixture, parent: u64) {
    let provider = &f.shared.provider;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let name = provider.as_str();
    let _local = enforce_intake_routing_on("mac-a");
    let ch = f.channel;
    let prepare = || parts_with_rest(&f.shared, provider, None, Some(f.discord.http.clone()));
    f.release.add_permits(1);
    ready(ch).await;
    let initial = execution::tests::admission(pool, name, ch, "peer").await;
    origin(pool, name, ch, "peer", initial).await;
    assert!(
        outbox::mark_done(pool, initial, "owner-http")
            .await
            .unwrap()
    );
    for round in 0..2 {
        let delivery = move_on_input(f, parent, round * 2, "mac-a").await;
        let row = outbox::claim_pending_for_target_except(pool, "mac-a", name, "worker", &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.id, delivery);
        assert!(
            outbox::mark_accepted(pool, delivery, "worker")
                .await
                .unwrap()
        );
        assert!(
            outbox::mark_spawned(pool, delivery, "worker")
                .await
                .unwrap()
        );
        let input = crate::services::discord::router::replay_admission::discord_input(
            name,
            ch,
            row.user_msg_id.parse().unwrap(),
            [],
            &row.user_text,
        );
        let start = || {
            crate::services::cluster::intake_router_hook::owner_record::input_start::admit_source(
                pool,
                &input,
                None,
                Some(json!(["queue", round, 1])),
                cutover::intake_route::input_writer,
            )
        };
        assert!(!start().await.unwrap().unwrap().local);
        owner_execution::refresh(provider, Some(pool)).await;
        let parts = prepare();
        assert!(!start().await.unwrap().unwrap().local);
        let io = parts.io.clone();
        let handles = host::start_managed(
            ShadowProvider::parse(name).unwrap(),
            false,
            execution_candidates()
                .into_iter()
                .filter(|(id, _, _)| *id == ch)
                .collect(),
            || parts,
        );
        f.handles.extend(handles);
        ready(ch).await;
        assert!(start().await.unwrap().unwrap().local);
        let port = io.port_for(ch).await.unwrap();
        let stamp = port.output_scope().and_then(|scope| scope.stamp());
        let post = || {
            port.post_origin_reply(
                ch,
                format!("answer {round}"),
                stamp.clone(),
                Some((90101 + round * 2) as u64),
                None,
                true,
            )
        };
        let sent = post().await;
        assert!(matches!(sent, PostOutcome::Created(_)), "{sent:?}");
        let away = move_on_input(f, parent, round * 2 + 1, "peer").await;
        assert!(matches!(post().await, PostOutcome::Withheld(_)));
        owner_execution::refresh(provider, Some(pool)).await;
        origin(pool, name, ch, "peer", away).await;
        assert!(outbox::mark_done(pool, away, "owner-http").await.unwrap());
    }
    let posts = f.discord.posts.lock().unwrap();
    assert_eq!(posts.len(), 2);
    for (i, post) in posts.iter().enumerate() {
        assert_eq!(post["content"], format!("answer {i}"));
        assert_eq!(
            post["message_reference"]["message_id"],
            (90101 + 2 * i).to_string()
        );
    }
}

#[tokio::test]
async fn i9307_owner_change_recovers_withheld_reply_once_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::i9307_owner_change_recovers_withheld_reply_once_pg"
    )) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let provider = ProviderKind::Codex;
    let ch = 73369945;
    let _selection = select(&provider, ch, "local", "local");
    let (_registry, shared) = runtime(&pool, provider.clone(), ch, "gateway").await;
    let discord = Discord::new().await;
    let prepare = || parts_with_rest(&shared, &provider, None, Some(discord.http.clone()));
    let parts = prepare();
    parts.gate.acquired();
    let port = parts.io.port_for(ch).await.unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
        .unwrap()
        .unwrap();
    let era = store
        .begin_fixture_era(&[ch], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                channel,
                policy_parent: None,
                initial_binding_seq: None,
                sources: vec![],
                initial_anchor: 100,
                build_digest: "test".into(),
                at: chrono::Utc::now(),
            })
        })
        .unwrap();
    let delivery = execution::tests::admission(&pool, "codex", ch, "local").await;
    origin(&pool, "codex", ch, "local", delivery).await;
    let mut writer = ChannelWriter::new(
        store.open_channel(&era, ch).unwrap().unwrap(),
        parts.gate,
        port,
        parts.io.lease(),
        parts.io.alarms(),
    );
    let reply = Derived::Piece(PieceWork {
        unit_key: UnitKey {
            channel_id: ch,
            provider: ShadowProvider::Codex,
            native_key: "first".into(),
            kind: UnitKind::Body,
        },
        index: 0,
        payload: "saved answer".into(),
        tool_card_members: vec![],
        notice_origin: None,
        reply: Some(ReplyRef::Fixed(90100)),
    });
    assert_eq!(writer.deliver(&reply).await, Step::Stopped);
    drop(writer);
    assert!(discord.posts.lock().unwrap().is_empty());
    for _ in 0..2 {
        owner_execution::refresh(&provider, Some(&pool)).await;
        let mut handles = host::start_managed(
            ShadowProvider::Codex,
            false,
            execution_candidates(),
            prepare,
        );
        ready(ch).await;
        handles.pop().unwrap().stop_and_join().await.unwrap();
        let posts = discord.posts.lock().unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0]["content"], "saved answer");
        assert_eq!(posts[0]["message_reference"]["message_id"], "90100");
    }
    pool.close().await;
}
