use super::*;
use crate::db::{
    agents::{channel_ai, channel_snapshot, quote_floor, visible},
    dispatched_sessions::rotation_selector::{
        SelectorClear, capture_selector_pg, clear_absent_selector_pg, clear_selector_pg,
    },
    session_transcripts::{
        at_clear_request, fetch_channel_prompt_since_clear, without_context_restore,
    },
};
use crate::services::chat::{
    actions::ClearCommand, mailbox_finish_turn, mailbox_try_start_turn_kinded,
    prompt::ChannelRecentContextManifestInput, ready_gateway_for_test,
};
use crate::services::tui_prompt_dedupe::binding_events as events;
use crate::services::turn_orchestrator::ActiveTurnKind;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Path {
    Slash,
    Text,
    Http,
    NewSession,
    Background,
    Terminal(&'static str),
    Native(bool),
    Forwarded,
}

fn terminal(channel_id: u64, provider: &str) {
    let hook = events::HookSignal::from_payload_for_test(
        "session_start",
        &serde_json::json!({"source":"clear"}),
    );
    let proposal = events::Proposal {
        channel_id,
        provider,
        tmux_session: "clear-path",
        session_id: Some("second"),
        path: "second",
        replaced: None,
        cause: events::CauseSource::Hook(hook.cause_for_test()),
        hook: Some(&hook),
    };
    let source = events::SourceId {
        session_id: "second".into(),
        path: "second".into(),
        dev: 1,
        ino: channel_id,
    };
    assert_eq!(
        events::record_verified(&proposal, &source).unwrap(),
        events::Committed::Appended
    );
    events::forget_channel_for_tests(channel_id);
}

async fn native(pool: &sqlx::PgPool, id: u64, present: bool) {
    let request = uuid::Uuid::new_v4();
    let channel = id.to_string();
    if !present {
        assert!(
            clear_absent_selector_pg(pool, "claude", "matrix", id, request)
                .await
                .unwrap()
        );
        return;
    }
    let row = sqlx::query_scalar("INSERT INTO sessions(session_key,provider,discord_token_hash,channel_id,identity_kind,status,claude_session_id)
        VALUES ($1,'claude','matrix',$1,'discord_channel','idle','first') RETURNING id")
        .bind(&channel).fetch_one(pool).await.unwrap();
    let snapshot = capture_selector_pg(pool, row, "claude", "matrix", &channel, None)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        clear_selector_pg(pool, &snapshot, request).await,
        Ok(SelectorClear::Cleared)
    ));
}

async fn record_previous_turn(pool: &sqlx::PgPool, channel: ChannelId) {
    use crate::db::session_transcripts::{
        capture_channel_clear_fence_for_test, clear_fence_pg_tests::entry,
        persist_turn_db_with_clear_fence_for_test,
    };
    let id = channel.get();
    let key = id.to_string();
    let turn = format!("old-{key}");
    let pg = Some(pool);
    let fence = capture_channel_clear_fence_for_test(pg, &key).await;
    let mut pair = entry(&turn, &key, 0);
    pair.user_message = "cleared-walnut";
    assert!(
        persist_turn_db_with_clear_fence_for_test(pg, pair, Some(fence))
            .await
            .unwrap()
    );
    let (pairs, _) = fetch_channel_prompt_since_clear(pool, &key, 3)
        .await
        .unwrap();
    assert_eq!(pairs[0].user_message, "cleared-walnut");
    ChannelRecentContextManifestInput::unread(
        pg,
        "claude",
        None,
        channel,
        Some("first"),
        (id, &[]),
        |_| false,
    )
    .await
    .unwrap();
    visible(pool, id, "claude", &[id], None).await.unwrap();
    assert_eq!(
        channel_snapshot(pool, id).await.unwrap()["read"]["claude"]["session"],
        "first"
    );
}

async fn exercise(rig: &Rig, path: Path, id: u64, command: u64, fresh: u64) {
    let shared = rig.shared();
    let channel = ChannelId::new(id);
    let io = shared.turn_io().unwrap();
    let mut user = serenity::User::default();
    user.id = serenity::UserId::new(OWNER);
    let clear = |cmd: ClearCommand| cmd.clear_all(&io, &rig.data, channel, &user);
    let run =
        |cmd: ClearCommand| cmd.run(&io, shared, &rig.data.provider, channel, OWNER, Vec::new());
    match path {
        Path::Slash | Path::Text | Path::Background => {
            if path == Path::Background {
                assert!(
                    mailbox_try_start_turn_kinded(
                        shared,
                        channel,
                        Arc::new(CancelToken::new()),
                        UserId::new(OWNER),
                        MessageId::new(command - 1),
                        ActiveTurnKind::Background
                    )
                    .await
                );
            }
            let cmd = if path == Path::Slash {
                ClearCommand::Slash(command)
            } else {
                ClearCommand::Text(command)
            };
            assert!(clear(cmd).await.unwrap().selector_cleared());
        }
        Path::Http | Path::NewSession => {
            let clear = run(ClearCommand::Http {
                reason: "matrix".into(),
            });
            let report = if path == Path::NewSession {
                at_clear_request(command, without_context_restore(id.to_string(), clear)).await
            } else {
                clear.await
            };
            assert!(report.unwrap().selector_cleared());
        }
        Path::Terminal(provider) => terminal(id, provider),
        Path::Native(present) => native(&rig.pool, id, present).await,
        Path::Forwarded => assert!(
            at_clear_request(command, run(ClearCommand::Forwarded("/clear")))
                .await
                .unwrap()
                .selector_cleared()
        ),
    }
    visible(
        &rig.pool,
        id,
        "claude",
        &[fresh],
        Some(discord_mock::BOT_ID),
    )
    .await
    .unwrap();
    if path == Path::Background {
        mailbox_finish_turn(shared, &ProviderKind::Claude, channel).await;
        assert!(shared.ready_for_input(channel, true).await);
    }
    rig.data
        .selected(channel, channel, false, Some(fresh + 1))
        .await
        .unwrap();
}

#[tokio::test]
async fn clear_paths_keep_only_later_input_pg() {
    use Path::*;
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    ready_gateway_for_test(rig.shared(), rig.ctx.clone());
    let pool = &rig.pool;
    let paths = [
        Http,
        NewSession,
        Slash,
        Text,
        Background,
        Terminal("claude"),
        Terminal("codex"),
        Terminal("antigravity"),
        Native(false),
        Native(true),
        Forwarded,
    ];
    let mut failures = Vec::new();
    for (i, path) in paths.into_iter().enumerate() {
        let id = 900_000_000_125_513_001 + i as u64;
        let channel = ChannelId::new(id);
        map_channel(rig.shared(), channel, &format!("clear-path-{i}")).await;
        channel_ai(pool, id, id, &ProviderKind::Claude, None)
            .await
            .unwrap();
        rig.clear(Entry::Slash, channel).await;
        assert_eq!(quote_floor(Some(pool), id).await.unwrap(), 60_163_003);
        record_previous_turn(pool, channel).await;
        let old = id + 1;
        let command = old + 1;
        let fresh = ((chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000)
            << 22)
            + i as u64;
        visible(pool, id, "claude", &[old], Some(discord_mock::BOT_ID))
            .await
            .unwrap();
        if path == Slash {
            visible(pool, id, "claude", &[fresh], Some(discord_mock::BOT_ID))
                .await
                .unwrap();
        }
        exercise(&rig, path, id, command, fresh).await;
        let state = discord_mock::DiscordMockState::new();
        state.allow_channel(id);
        for (n, word) in [(old, "cleared-walnut"), (fresh, "fresh-apricot")] {
            let mut msg = discord_mock::history_message_json(n, word, true);
            msg["channel_id"] = id.to_string().into();
            state.seed_history_message(msg);
        }
        let (proxy, gateway, server) = discord_mock::start(state).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        let input = ChannelRecentContextManifestInput::unread(
            Some(pool),
            "claude",
            Some(&ctx.http),
            channel,
            matches!(path, Terminal(_)).then_some("second"),
            (fresh + 1, &[]),
            |_| false,
        )
        .await
        .unwrap()
        .unwrap();
        let floor = quote_floor(Some(pool), id).await.unwrap();
        if matches!(path, Terminal(_)) {
            rig.data
                .selected(channel, channel, false, Some(fresh + 1))
                .await
                .unwrap();
        }
        let snapshot = channel_snapshot(pool, id).await.unwrap();
        let (pairs, boundary) = fetch_channel_prompt_since_clear(pool, &id.to_string(), 3)
            .await
            .unwrap();
        let old_present = input.rendered_context.contains("cleared-walnut");
        let fresh_present = input.rendered_context.contains("fresh-apricot");
        if old_present
            || !fresh_present
            || floor < old
            || floor >= fresh
            || snapshot["floor"] != floor
            || snapshot["read"]["claude"]["pending"]["id"] != fresh + 1
            || (matches!(path, Slash | Text | Background | NewSession | Forwarded)
                && floor != command)
            || !pairs.is_empty()
            || boundary.is_none()
        {
            failures.push(format!(
                "{path:?} old_present={old_present} fresh_present={fresh_present} floor={floor} \
                 old={old} command={command} fresh={fresh} snapshot_floor={} pending={} pairs={} boundary={}",
                snapshot["floor"],
                snapshot["read"]["claude"]["pending"]["id"],
                pairs.len(),
                boundary.is_some(),
            ));
        }
        server.abort();
    }
    rig.finish().await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
