use super::*;
use crate::db::{
    agents::{channel_ai, channel_snapshot, finish_switch, visible},
    dispatched_sessions::rotation_selector::{
        SelectorClear, capture_selector_pg, clear_absent_selector_pg, clear_selector_pg,
    },
    session_transcripts::{
        at_clear_request, fetch_channel_prompt_since_clear, without_context_restore,
    },
    turns::{TerminalOutcome, TurnReceipt, discord_turn_id, record_turn_receipt},
};
use crate::services::chat::{
    actions::ClearCommand, mailbox_finish_turn, mailbox_try_start_turn_kinded,
    prompt::ChannelRecentContextManifestInput as History, ready_gateway_for_test,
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

fn terminal(channel_id: u64, provider: &str, pending: bool) {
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
    if pending {
        let result = events::record_pending(&proposal).unwrap();
        assert_eq!(result, events::PendingRecord::Recorded);
    } else {
        let source = events::SourceId {
            session_id: "second".into(),
            path: "second".into(),
            dev: 1,
            ino: channel_id,
        };
        let result = events::record_verified(&proposal, &source).unwrap();
        assert_eq!(result, events::Committed::Appended);
    }
    events::forget_channel_for_tests(channel_id);
}

async fn native(pool: &sqlx::PgPool, id: u64, present: bool) -> anyhow::Result<()> {
    let request = uuid::Uuid::new_v4();
    let channel = id.to_string();
    if !present {
        let clear = clear_absent_selector_pg(pool, "claude", "matrix", id, request);
        assert!(clear.await.map_err(anyhow::Error::msg)?);
        return Ok(());
    }
    let row = sqlx::query_scalar("INSERT INTO sessions(session_key,provider,discord_token_hash,channel_id,identity_kind,status,claude_session_id)
        VALUES ($1,'claude','matrix',$1,'discord_channel','idle','first') RETURNING id")
        .bind(&channel).fetch_one(pool).await?;
    let snapshot = capture_selector_pg(pool, row, "claude", "matrix", &channel, None)
        .await
        .map_err(anyhow::Error::msg)?
        .expect("seeded session must have a selector");
    let clear = clear_selector_pg(pool, &snapshot, request)
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(matches!(clear, SelectorClear::Cleared));
    Ok(())
}

async fn record_previous_turn(pool: &sqlx::PgPool, channel: ChannelId) -> anyhow::Result<()> {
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
    assert!(persist_turn_db_with_clear_fence_for_test(pg, pair, Some(fence)).await?);
    let (pairs, _) = fetch_channel_prompt_since_clear(pool, &key, 3).await?;
    assert_eq!(pairs[0].user_message, "cleared-walnut");
    History::unread(
        pg,
        "claude",
        None,
        channel,
        Some("first"),
        (id, &[]),
        |_| false,
    )
    .await?;
    visible(pool, id, "claude", &[id], None).await?;
    assert_eq!(
        channel_snapshot(pool, id).await?["read"]["claude"]["session"],
        "first"
    );
    Ok(())
}

async fn exercise(rig: &Rig, path: Path, id: u64, command: u64) -> anyhow::Result<()> {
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
                let token = Arc::new(CancelToken::new());
                let user = UserId::new(OWNER);
                let message = MessageId::new(command - 1);
                let kind = ActiveTurnKind::Background;
                assert!(
                    mailbox_try_start_turn_kinded(shared, channel, token, user, message, kind)
                        .await
                );
            }
            let cmd = if path == Path::Slash {
                ClearCommand::Slash(command)
            } else {
                ClearCommand::Text(command)
            };
            assert!(clear(cmd).await?.selector_cleared());
        }
        Path::Http | Path::NewSession => {
            let clear = run(ClearCommand::Http {
                reason: "matrix".into(),
            });
            let report = if path == Path::NewSession {
                without_context_restore(id.to_string(), clear).await
            } else {
                clear.await
            };
            assert!(report?.selector_cleared());
        }
        Path::Terminal(provider) => terminal(id, provider, provider != "antigravity"),
        Path::Native(present) => native(&rig.pool, id, present).await?,
        Path::Forwarded => assert!(
            at_clear_request(command, run(ClearCommand::Forwarded("/clear")))
                .await?
                .selector_cleared()
        ),
    }
    if path == Path::Background {
        mailbox_finish_turn(shared, &ProviderKind::Claude, channel).await;
        assert!(shared.ready_for_input(channel, true).await);
    }
    Ok(())
}

#[tokio::test]
async fn clear_paths_keep_only_later_input_pg() -> anyhow::Result<()> {
    use Path::*;
    use ProviderKind::{Claude, Codex};
    use discord_mock::{BOT_ID, DiscordMockState, history_message_json};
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
        let key = id.to_string();
        map_channel(rig.shared(), channel, &format!("clear-path-{i}")).await;
        channel_ai(pool, id, id, &Claude, None).await?;
        rig.clear(Entry::Slash, channel).await;
        assert_eq!(channel_snapshot(pool, id).await?["floor"], 60_163_003);
        record_previous_turn(pool, channel).await?;
        let command = id + 2;
        let first = ((chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000)
            << 22)
            + i as u64;
        let post = |n| async move { visible(pool, id, "claude", &[n], Some(BOT_ID)).await };
        post(id + 1).await?;
        if path == Slash {
            post(first - 1).await?;
        }
        if path == NewSession {
            post(command + 1).await?;
        }
        exercise(&rig, path, id, command).await?;
        rig.data
            .selected(channel, channel, false, None)
            .await
            .unwrap();
        let floor = channel_snapshot(pool, id).await?["floor"].as_u64().unwrap();
        let provider = if path == Terminal("claude") {
            channel_ai(pool, id, id, &Claude, Some(&Codex)).await?;
            finish_switch(pool, id, &Claude, &Codex).await?;
            "codex"
        } else {
            "claude"
        };

        post(first - 1).await?;
        let receipt = TurnReceipt {
            turn_id: &discord_turn_id(id, first),
            channel_id: &key,
            provider,
            agent_id: None,
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[],
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        };
        record_turn_receipt(pool, &receipt).await?;
        visible(pool, id, provider, &[first], None).await?;
        post(first + 1).await?;
        post(first + 2).await?;
        let state = DiscordMockState::new();
        state.allow_channel(id);
        for (n, word, reply) in [
            (id + 1, "cleared-walnut", None),
            (first - 1, "late-before", None),
            (first, "new-human", None),
            (first + 1, "late-after", Some(id)),
            (first + 2, "fresh-apricot", Some(first)),
        ] {
            let mut msg = history_message_json(n, word, n != first);
            msg["channel_id"] = key.clone().into();
            if let Some(target) = reply {
                msg["message_reference"] = serde_json::json!({"type":0, "channel_id":key, "message_id":target.to_string()});
            }
            state.seed_history_message(msg);
        }
        let (proxy, gateway, server) = discord_mock::start(state).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        let next = first + 3;
        let http = Some(ctx.http.as_ref());
        let input = History::unread(
            Some(pool),
            provider,
            http,
            channel,
            None,
            (next, &[]),
            |_| false,
        )
        .await?
        .unwrap();
        server.abort();
        if let Terminal(p) = path
            && p != "antigravity"
        {
            terminal(id, p, false);
            crate::services::chat::terminal::clears::sync(pool, id).await?;
        }
        let snapshot = channel_snapshot(pool, id).await?;
        visible(pool, id, provider, &[next], None).await?;
        let read = channel_snapshot(pool, id).await?;
        let (pairs, boundary) = fetch_channel_prompt_since_clear(pool, &key, 3).await?;
        let text = &input.rendered_context;
        let missing = ["new-human", "fresh-apricot"].map(|s| !text.contains(s));
        let stale = ["cleared-walnut", "late-before", "late-after"].map(|s| text.contains(s));
        if stale.contains(&true)
            || missing.contains(&true)
            || !(command..first).contains(&floor)
            || snapshot["floor"] != floor
            || snapshot["read"][provider]["pending"]["id"] != next
            || read["read"][provider]["seen"] != next
            || (matches!(path, Slash | Text | Background | Forwarded) && floor != command)
            || (path == NewSession && floor <= command + 1)
            || !pairs.is_empty()
            || boundary.is_none()
        {
            failures.push(format!(
                "{path:?} stale={stale:?} missing={missing:?} floor={floor} command={command} \
                 first={first} after={} pending={} seen={} pairs={} boundary={}",
                snapshot["floor"],
                snapshot["read"][provider]["pending"]["id"],
                read["read"][provider]["seen"],
                pairs.len(),
                boundary.is_some(),
            ));
        }
    }
    rig.finish().await;
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}
