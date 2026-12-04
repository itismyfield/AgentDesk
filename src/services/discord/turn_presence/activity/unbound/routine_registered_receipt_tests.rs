use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;

#[tokio::test(flavor = "current_thread")]
async fn registered_receipt_raw_proof_keeps_exact_keys_empty_queries_and_invalid_rows_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let has_owned_session_index: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1
             FROM pg_index AS i
             JOIN pg_class AS c ON c.oid = i.indexrelid
             JOIN pg_am AS am ON am.oid = c.relam
             JOIN pg_attribute AS a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0]
             WHERE i.indrelid = 'routine_runs'::regclass AND a.attname = 'owned_tmux_session'
               AND am.amname = 'btree' AND i.indisvalid AND i.indpred IS NULL
         )",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        has_owned_session_index,
        "routine_runs needs a valid B-tree index with owned_tmux_session as its first key"
    );
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('r', 'r.js', 'r')")
        .execute(&pool)
        .await
        .unwrap();
    let name = "AgentDesk-claude-routine-registered-proof";
    let absent = "AgentDesk-claude-routine-absent-proof";
    let orphan = "AgentDesk-claude-routine-orphan-proof";
    let unstarted = "AgentDesk-claude-routine-unstarted-proof";
    let no_channel = "AgentDesk-claude-routine-no-channel-proof";
    let mixed = "AgentDesk-claude-routine-mixed-proof";
    let codex_name = "AgentDesk-codex-routine-provider-proof";
    let runtime = |provider, token: &str| ReceiptRuntime {
        provider,
        token_hash: token.into(),
    };
    let runtimes = vec![
        runtime(ProviderKind::Claude, "a"),
        runtime(ProviderKind::Claude, "b"),
        runtime(ProviderKind::Claude, "a"),
        runtime(ProviderKind::Codex, "c"),
    ];
    let key = |token, provider: &ProviderKind, name| {
        adk_session::build_namespaced_session_key(token, provider, name)
    };
    let first = key("a", &ProviderKind::Claude, name);
    let second = key("b", &ProviderKind::Claude, name);
    let rogue = key("unregistered", &ProviderKind::Claude, name);
    let wrong_host = format!(
        "claude/a/not-{}:{name}",
        crate::services::platform::hostname_short()
    );
    let wrong_provider = key("c", &ProviderKind::Codex, name);
    let [orphan_key, unstarted_key, no_channel_key, mixed_key] =
        [orphan, unstarted, no_channel, mixed].map(|name| key("a", &ProviderKind::Claude, name));
    for (id, owned, turn, channel) in [
        ("z-valid", first.as_str(), Some("turn-z"), Some("69184902")),
        ("a-valid", first.as_str(), Some("turn-a"), Some("69184901")),
        ("invalid", second.as_str(), None, Some("bad-channel")),
        ("rogue", rogue.as_str(), Some("turn"), Some("69184901")),
        (
            "wrong-host",
            wrong_host.as_str(),
            Some("turn"),
            Some("69184901"),
        ),
        (
            "wrong-provider",
            wrong_provider.as_str(),
            Some("turn"),
            Some("69184901"),
        ),
        ("orphan", &orphan_key, Some("turn"), Some("69184902")),
        ("unstarted", &unstarted_key, None, Some("69184902")),
        ("no-channel", &no_channel_key, Some("turn"), None),
        ("mixed-valid", &mixed_key, Some("turn"), Some("69184902")),
        ("mixed-invalid", &mixed_key, None, Some("69184902")),
    ] {
        sqlx::query("INSERT INTO routine_runs (id, routine_id, status, owned_tmux_session, turn_id, result_json, finished_at) VALUES ($1, 'r', 'succeeded', $2, $3, $4, NOW())")
            .bind(id).bind(owned).bind(turn)
            .bind(channel.map(|channel| serde_json::json!({"channel_id": channel})))
            .execute(&pool).await.unwrap();
    }
    let names = [
        name, absent, codex_name, orphan, unstarted, no_channel, mixed, "claude",
    ]
    .map(str::to_owned);
    let proof = routine_turn_evidence(&pool, &runtimes, &names)
        .await
        .unwrap();
    assert_eq!(
        proof.keys.len(),
        13,
        "provider/token pairs were dropped or duplicate runtimes duplicated a key"
    );
    assert_eq!(
        proof.keys[&first]
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["a-valid", "z-valid"]
    );
    assert_eq!(
        proof.keys[&first].channels(),
        [69_184_901, 69_184_902].into_iter().collect()
    );
    assert!(!proof.keys[&first].invalid());
    assert!(proof.keys[&second].invalid());
    assert_eq!(
        proof.keys[&second].rows[0].channel_id.as_deref(),
        Some("bad-channel")
    );
    assert!(
        proof.keys[&key("a", &ProviderKind::Claude, absent)]
            .rows
            .is_empty()
    );
    assert!(
        proof.keys[&key("b", &ProviderKind::Claude, absent)]
            .rows
            .is_empty()
    );
    assert!(
        proof.keys[&key("c", &ProviderKind::Codex, codex_name)]
            .rows
            .is_empty()
    );
    assert!(!proof.keys.contains_key(&rogue));
    assert!(!proof.keys.contains_key(&wrong_host));
    assert!(!proof.keys.contains_key(&wrong_provider));
    assert!(proof.self_claim(name, 69_184_901));
    let orphan_receipt = &proof.keys[&orphan_key];
    assert_eq!(
        orphan_receipt.channels(),
        [69_184_902].into_iter().collect()
    );
    assert!(!orphan_receipt.invalid());
    assert!(proof.self_claim(orphan, 69_184_902));
    for invalid in [&unstarted_key, &no_channel_key] {
        assert!(proof.keys[invalid].invalid());
        assert!(proof.keys[invalid].channels().is_empty());
    }
    let mixed_receipt = &proof.keys[&mixed_key];
    assert!(mixed_receipt.invalid());
    assert_eq!(mixed_receipt.rows.len(), 2);
    assert_eq!(mixed_receipt.channels(), [69_184_902].into_iter().collect());
    assert_eq!(
        proof,
        routine_turn_evidence(&pool, &runtimes, &names)
            .await
            .unwrap()
    );
    pool.close().await;
    assert!(
        routine_turn_evidence(&pool, &runtimes, &names)
            .await
            .is_err()
    );
    db.drop().await;
}
