use super::*;

fn closed_ending() -> serde_json::Value {
    let mut rows = Vec::new();
    {
        for input in ["F1", "F2", "F3"] {
            rows.push(json!({"type":"user","uuid":input,"sessionId":"native-session","message":{"content":input}}));
        }
    }
    rows.push(json!({"type":"assistant","uuid":"closing","apiBlockIndex":0,"message":{"id":"closed-reply","content":[{"type":"text","text":""}],"stop_reason":"end_turn"}}));
    rows.push(json!({"type":"system","subtype":"turn_duration","durationMs":1200}));
    serde_json::Value::Array(rows)
}

fn closed_plan(f: &Fixture) -> Option<Manifest> {
    manifest::build_closed_episode(
        &f.root,
        manifest::Query {
            provider: &ProviderKind::Claude,
            channel: f.row.channel_id,
            path: &f.source.path,
            file: (f.source.dev, f.source.ino),
            range: (f.row.turn_start_offset.unwrap(), f.row.last_offset),
        },
        Instant::now() + std::time::Duration::from_secs(10),
    )
}

#[tokio::test]
async fn closed_manifest_accepts_merged_inputs_and_empty_body_without_discord() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    for (channel, bodies) in [(928410, &["reply"][..]), (928411, &[][..])] {
        let f = Fixture::new_scoped(
            channel,
            ProviderKind::Claude,
            bodies,
            0,
            Some(closed_ending()),
            None,
            (0, false, false, PostEvidence::Exact),
        )
        .await;
        let plan = closed_plan(&f).expect("one completed merged episode");
        assert!(plan.completed);
        assert_eq!(plan.pieces.is_empty(), bodies.is_empty());
        assert_eq!(
            range_receipts(
                &f.root,
                channel,
                None,
                42,
                &plan,
                Instant::now() + std::time::Duration::from_secs(10),
            )
            .await,
            Some(true)
        );
        assert_eq!(f.port.reads.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn closed_merged_range_needs_all_local_and_pg_receipts_without_http_pg() {
    use crate::services::discord::krx_tui_o_test_host::repost_probe::{Fake, run};
    use crate::services::tui_o::repost::{
        identity::IDENTITY_VERSION,
        io::probe::matcher::ObservedMessage,
        o_piece_delivery::{self as db, NewDelivery},
        runner::Runner,
    };
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    tokio::time::resume();
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "closed_mixed",
        "mixed O receipts",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    tokio::time::pause();
    let f = Fixture::new_scoped(
        928412,
        ProviderKind::Claude,
        &["local prefix.", "PG tail"],
        2,
        Some(closed_ending()),
        None,
        (0, false, false, PostEvidence::Exact),
    )
    .await;
    tokio::time::resume();
    let plan = closed_plan(&f).expect("closed range");
    let piece = &plan.pieces[1];
    let key = PieceKey::new(piece.key.clone(), piece.index).unwrap();
    assert!(matches!(
        fixture_local(&f)
            .unwrap()
            .latest_piece(&piece.key, piece.index)
            .unwrap()
            .1
            .outcome,
        Some(PieceOutcome::Unresolved(_))
    ));
    let reads = f.port.reads.load(Ordering::SeqCst);
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    assert_eq!(
        range_receipts(
            &f.root,
            f.row.channel_id,
            Some(&pool),
            42,
            &plan,
            deadline
        )
        .await,
        Some(false)
    );
    assert_eq!(f.port.reads.load(Ordering::SeqCst), reads);
    db::admit(
        &pool,
        &NewDelivery::uncertain_for_test(
            key,
            piece.payload.clone(),
            IDENTITY_VERSION,
            snowflake(500),
            42,
            1,
            "fixture".into(),
        ),
    )
    .await
    .unwrap();
    let proof = snowflake(380);
    let observed = |id, content: String| ObservedMessage {
        id,
        channel_id: f.row.channel_id,
        author_id: 42,
        content,
        rich_embeds: 0,
        footers: Vec::new(),
        nonce: None,
    };
    let message = f.port.messages.lock().unwrap()[1].clone();
    let reader = Fake::with([
        observed(proof, "proof".into()),
        observed(message.id, message.content),
    ]);
    let mut runner = Runner::new(pool.clone(), 42, run("mixed"));
    runner
        .tick_for_test(
            f.row.channel_id,
            &reader,
            &[proof],
            Instant::now() - std::time::Duration::from_secs(60),
        )
        .await
        .unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    assert_eq!(
        range_receipts(
            &f.root,
            f.row.channel_id,
            Some(&pool),
            42,
            &plan,
            deadline
        )
        .await,
        Some(true)
    );
    assert_eq!(f.port.reads.load(Ordering::SeqCst), reads);
    pool.close().await;
    db.drop().await;
}
