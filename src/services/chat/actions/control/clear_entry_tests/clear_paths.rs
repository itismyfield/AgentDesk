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
    actions::ClearCommand,
    mailbox_finish_turn, mailbox_try_start_turn_kinded,
    messenger::READER,
    prompt::{
        ChannelRecentContextManifestInput as History, DispatchProfile, load_channel_recent_context,
    },
    ready_gateway_for_test,
    terminal::clears,
};
use crate::services::tui_prompt_dedupe::binding_events as events;
use crate::services::turn_orchestrator::ActiveTurnKind;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Path {
    Slash,
    Notice,
    Scheduled,
    Failed,
    Retry,
    Providers(bool),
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

const CLAUDE_ID: &str = "aabf50ce-282f-4570-bb50-ac7b26391121";
const CODEX_ID: &str = "fc3532b5-a423-433d-9987-4dd62d643b41";

async fn native(pool: &sqlx::PgPool, id: u64, p: &str, present: bool) -> anyhow::Result<()> {
    let request = uuid::Uuid::new_v4();
    let channel = id.to_string();
    if !present {
        let clear = clear_absent_selector_pg(pool, p, "matrix", id, request);
        assert!(clear.await.map_err(anyhow::Error::msg)?);
        return Ok(());
    }
    let row = sqlx::query_scalar("INSERT INTO sessions(session_key,provider,discord_token_hash,channel_id,identity_kind,status,claude_session_id)
        VALUES ($1,$2,'matrix',$3,'discord_channel','idle',$4) RETURNING id")
        .bind(format!("{p}:{id}")).bind(p).bind(&channel)
        .bind(if p == "claude" { CLAUDE_ID } else { CODEX_ID }).fetch_one(pool).await?;
    let snapshot = capture_selector_pg(pool, row, p, "matrix", &channel, None)
        .await
        .map_err(anyhow::Error::msg)?
        .expect("seeded session must have a selector");
    let clear = clear_selector_pg(pool, &snapshot, request)
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(matches!(clear, SelectorClear::Cleared));
    Ok(())
}

async fn record_previous_turn(
    pool: &sqlx::PgPool,
    channel: ChannelId,
    path: Path,
) -> anyhow::Result<()> {
    use crate::db::session_transcripts::{
        capture_channel_clear_fence_for_test, clear_fence_pg_tests::entry,
        persist_turn_db_with_clear_fence_for_test,
    };
    let id = channel.get();
    let key = id.to_string();
    let pg = Some(pool);
    let fence = capture_channel_clear_fence_for_test(pg, &key).await;
    for word in [
        "outside-window",
        "one-walnut",
        "two-walnut",
        "cleared-walnut",
    ] {
        let turn = format!("old-{key}-{word}");
        let mut pair = entry(&turn, &key, 0);
        pair.user_message = word;
        if matches!(path, Path::Providers(_)) && word != "one-walnut" {
            pair.provider = Some("codex");
        }
        let saved = persist_turn_db_with_clear_fence_for_test(pg, pair, Some(fence.clone()));
        assert!(saved.await?);
    }
    let session = Some("first");
    History::unread(
        pg,
        "claude",
        None,
        channel,
        session,
        (id, &[]),
        (|_| false, crate::services::chat::messenger::post_url),
    )
    .await?;
    visible(pool, id, "claude", &[id], None).await?;
    let read = channel_snapshot(pool, id).await?;
    assert_eq!(read["read"]["claude"]["session"], "first");
    Ok(())
}

async fn exercise(rig: &Rig, path: Path, id: u64, command: u64) -> anyhow::Result<()> {
    use Path::*;
    let shared = rig.shared();
    let channel = ChannelId::new(id);
    let io = shared.turn_io(channel).unwrap();
    let clear =
        |cmd: ClearCommand| cmd.clear_all(&io, &rig.data, channel, UserId::new(OWNER), false);
    let run = |cmd: ClearCommand| cmd.run(&io, shared, &rig.data.provider, channel, OWNER);
    match path {
        Slash | Text | Background | Notice | Scheduled | Failed | Retry => {
            if path == Background {
                let token = Arc::new(CancelToken::new());
                let user = UserId::new(OWNER);
                let message = MessageId::new(command - 1);
                let kind = ActiveTurnKind::Background;
                assert!(
                    mailbox_try_start_turn_kinded(shared, channel, token, user, message, kind)
                        .await
                );
            }
            let cmd = if path == Slash {
                ClearCommand::Slash(command)
            } else {
                ClearCommand::Text(command)
            };
            assert!(clear(cmd).await?.selector_cleared());
        }
        Http | NewSession => {
            let clear = run(ClearCommand::Http {
                reason: "matrix".into(),
            });
            let report = if path == NewSession {
                without_context_restore(id.to_string(), clear).await
            } else {
                clear.await
            };
            assert!(report?.selector_cleared());
        }
        Terminal(provider) => terminal(id, provider, provider != "antigravity"),
        Native(present) => native(&rig.pool, id, "claude", present).await?,
        Providers(present) => {
            at_clear_request(command, native(&rig.pool, id, "claude", present)).await?;
            at_clear_request(command, native(&rig.pool, id, "codex", true)).await?;
        }
        Forwarded => assert!(
            at_clear_request(command, run(ClearCommand::Forwarded("/clear")))
                .await?
                .selector_cleared()
        ),
    }
    if path == Background {
        mailbox_finish_turn(shared, &ProviderKind::Claude, channel).await;
        assert!(shared.ready_for_input(channel, true).await);
    }
    Ok(())
}

#[tokio::test]
async fn clear_paths_keep_only_later_input_pg() -> anyhow::Result<()> {
    use Path::*;
    use ProviderKind::{Antigravity, Claude, Codex};
    use discord_mock::{BOT_ID, DiscordMockState, history_message_json};
    let rig = Rig::switching().await;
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
        Notice,
        Scheduled,
        Failed,
        Retry,
        Providers(true),
        Providers(false),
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
        record_previous_turn(pool, channel, path).await?;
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
        let switch = |old, new| async move {
            channel_ai(pool, id, id, &old, Some(&new)).await?;
            finish_switch(pool, id, &old, &new).await
        };
        let current = match path {
            Terminal("claude" | "codex") => Codex,
            Failed => Antigravity,
            _ => Claude,
        };
        if current != Claude {
            switch(Claude, current.clone()).await?;
        }
        let mut provider = current.as_str();
        let pg = Some(pool);
        let direct = matches!(path, Scheduled | Terminal("codex"));
        let fresh = if direct { first - 1 } else { first + 2 };
        let state = DiscordMockState::new();
        state.allow_channel(id);
        let message = |n, word| {
            let mut msg = history_message_json(n, word, n != first);
            msg["channel_id"] = key.clone().into();
            msg
        };
        let reference =
            |n: u64| serde_json::json!({"type":0, "channel_id":key, "message_id":n.to_string()});
        let notice = message(first - 2, "notice-card");
        let mut late = message(first + 3, "late-after");
        late["message_reference"] = reference(id);
        state.seed_history_message(late);
        state.seed_history_message(notice.clone());
        for (n, word) in [
            (id + 1, "cleared-walnut"),
            (first, "new-human"),
            (fresh, "fresh-apricot"),
        ] {
            state.seed_history_message(message(n, word));
        }
        if !direct {
            state.seed_history_message(message(first + 1, "late-before"));
        }
        let (proxy, gateway, server) = discord_mock::start(state).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        let http = Some(ctx.http.as_ref());
        let read = |p, n| {
            History::unread(
                pg,
                p,
                http,
                channel,
                None,
                (n, &[]),
                (|_| false, crate::services::chat::messenger::post_url),
            )
        };
        post(first - 2).await?;
        let synthetic = crate::domain::human_input::SYNTHETIC_KEY_BASE + 42;
        let prepared = match path {
            Notice => {
                let mut msg = message(first, "reply");
                msg["message_reference"] = reference(first - 2);
                msg["referenced_message"] = notice;
                let reply = serde_json::from_value(msg)?;
                let quote = (READER.reply_context)(&ctx.http, channel, &reply)
                    .await
                    .unwrap();
                assert!(quote.contains("notice-card"), "{quote}");
                false
            }
            Scheduled => read(provider, synthetic).await?.0,
            Terminal("codex") => clears::prepare(pool, id).await?,
            _ => false,
        };
        assert_eq!(prepared, direct);
        let profile = DispatchProfile::Full;
        let check = async |first| {
            let load =
                load_channel_recent_context(pg, channel, None, false, first, false, profile, false);
            let window = load.await.unwrap();
            if first && path != NewSession {
                assert_eq!(window.pair_count, 3, "{path:?}");
                let text = &window.rendered_context;
                assert!(!text.contains("outside-window"));
                if let Providers(present) = path {
                    let expected = if present { CLAUDE_ID } else { CODEX_ID };
                    assert_eq!(text.matches("[직전 세션").count(), 1, "{text}");
                    assert!(text.contains(expected), "{text}");
                }
                for word in ["one-walnut", "two-walnut", "cleared-walnut"] {
                    assert_eq!(text.matches(word).count(), 1, "{path:?}");
                }
            } else {
                assert!(window.rendered_context.is_empty(), "{path:?}");
            }
        };
        if direct {
            check(prepared).await;
            visible(pool, id, provider, &[fresh], Some(BOT_ID)).await?;
            if path == Scheduled {
                assert_eq!(read(provider, synthetic).await?, (true, None));
                assert_eq!(read(provider, synthetic + 1).await?, (false, None));
            }
        } else {
            post(first + 1).await?;
        }
        let (restore, initial) = read(provider, first).await?;
        assert_eq!(restore, !direct);
        check(restore).await;
        if direct {
            assert!(initial.unwrap().rendered_context.contains("fresh-apricot"));
        } else if path != Providers(true) {
            visible(pool, id, provider, &[fresh], Some(BOT_ID)).await?;
            if path == Retry {
                let before = channel_snapshot(pool, id).await?;
                at_clear_request(command, native(pool, id, "codex", true)).await?;
                assert_eq!(channel_snapshot(pool, id).await?, before);
                let (retry, history) = read(provider, first).await?;
                assert!(retry && history.is_none());
                check(retry).await;
            }
        }
        let receipt = TurnReceipt {
            turn_id: &discord_turn_id(id, first),
            channel_id: &key,
            provider,
            agent_id: None,
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[],
            outcome: if path == Failed {
                TerminalOutcome::Failed
            } else {
                TerminalOutcome::Completed
            },
            confirmed_at: chrono::Utc::now(),
        };
        record_turn_receipt(pool, &receipt).await?;
        if path != Failed {
            visible(pool, id, provider, &[first], None).await?;
        }
        if path == Providers(true) {
            for _ in 0..2 {
                assert!(!read(provider, first - 3).await?.0);
            }
            post(fresh).await?;
        }
        if matches!(path, Scheduled | Failed) {
            switch(current.clone(), Codex).await?;
            provider = "codex";
        }
        post(first + 3).await?;
        let next = first + 4;
        let (again, input) = read(provider, next).await?;
        assert!(!again);
        check(again).await;
        if path == Retry {
            assert!(!read(provider, next).await?.0);
        }
        let input = input.unwrap();
        server.abort();
        if let Terminal(p) = path
            && p != "antigravity"
        {
            terminal(id, p, false);
            clears::sync(pool, id).await?;
        }
        let snapshot = channel_snapshot(pool, id).await?;
        visible(pool, id, provider, &[next], None).await?;
        let read = channel_snapshot(pool, id).await?;
        let (pairs, boundary) = fetch_channel_prompt_since_clear(pool, &key, 3).await?;
        let text = &input.rendered_context;
        let missing = ["new-human", "fresh-apricot"].map(|s| !text.contains(s));
        let stale = ["cleared-walnut", "late-before", "late-after", "notice-card"]
            .map(|s| text.contains(s));
        if stale.contains(&true)
            || missing.contains(&true)
            || !(command..first).contains(&floor)
            || snapshot["floor"] != floor
            || snapshot["floor_from_input"] != if direct { first - 2 } else { first + 1 }
            || snapshot["read"][provider]["pending"]["id"] != next
            || read["read"][provider]["seen"] != next
            || (!matches!(path, Http | NewSession | Terminal(_) | Native(_)) && floor != command)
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
