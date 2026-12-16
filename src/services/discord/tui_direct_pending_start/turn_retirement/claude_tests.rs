use serde_json::json;

use super::test_support::*;
use super::*;
use crate::services::tui_o::turn_mode::{TestConfirmation, transcript_turns};

fn selecting(channel: u64) -> TurnConfig {
    TurnConfig {
        channels: [channel].into(),
        all_owned: Some(false),
    }
}

#[cfg(unix)]
fn finish_prompt(takeover: &SourceBinding) {
    let end = [
        line(
            json!({"type": "assistant", "sessionId": SESSION, "uuid": "a1", "apiBlockIndex": 0,
            "message": {"id": "m1", "role": "assistant",
            "content": [{"type": "text", "text": "done"}]}}),
        ),
        line(
            json!({"type": "system", "subtype": "turn_duration", "durationMs": 5,
            "sessionId": SESSION}),
        ),
    ]
    .concat();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&takeover.source.path);
    std::io::Write::write_all(file.as_mut().unwrap(), end.as_bytes()).unwrap();
}

#[cfg(unix)]
#[test]
fn claude_takeover_keeps_transcript_idle_while_legacy_is_unfinished() {
    use crate::services::discord::inflight;
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let channel = 64_761_805;
    let takeover = seed_takeover(&root, channel, "n-taken");
    let confirm = || confirm_takeover(channel, &selecting(channel), &takeover, |_| false);
    assert_eq!(
        confirm(),
        Confirmation::Retry("the taken execution has not ended".into())
    );
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        1,
        7,
        8,
        "hi".into(),
        None,
        None,
        None,
        None,
        0,
    );
    inflight::save_inflight_state(&row).unwrap();
    finish_prompt(&takeover);
    assert!(ended(&takeover).is_ok());
    assert_eq!(
        confirm(),
        Confirmation::Retry("an inflight turn has no terminal delivery yet".into())
    );
    assert!(!transcript_turns(channel));
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&takeover.source.path)
        .unwrap();
    let next = line(json!({"type": "user", "sessionId": SESSION, "uuid": "u2",
        "message": {"role": "user", "content": "next"}}));
    std::io::Write::write_all(&mut file, next.as_bytes()).unwrap();
    assert!(ended(&takeover).is_err());
    row.terminal_delivery_committed = true;
    inflight::save_inflight_state(&row).unwrap();
    assert_eq!(confirm(), Confirmation::Confirmed);
    let _confirmed = TestConfirmation::confirmed(channel);
    assert_eq!(
        store()
            .unwrap()
            .takeover_end(channel)
            .unwrap()
            .unwrap()
            .basis,
        "transcript_idle"
    );
}

/// A takeover committed before a restart is not confirmed at boot, where its turn may still run;
/// the task boot started confirms it once the taken turn ends, with no adoption in this process.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn claude_takeover_turn_mode_waits_at_boot_and_its_task_confirms_after_the_turn() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let root = root.as_path();
    let channel = 64_761_803;
    let takeover = prompted(root, channel);
    taken(root, channel, &takeover.source);
    bound(root, channel, &takeover.source, &["n-taken"]);
    let config: crate::config::Config = serde_json::from_value(json!({"server": {},
        "agents": [{"id": "c", "name": "C",
            "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [channel]}, "turn": {"channels": [channel]}}}))
    .unwrap();
    let boot = crate::services::tui_o::channel_policy::BootChannels::validate(&config).unwrap();
    let committed = crate::services::tui_o::channel_policy::Adoption::Committed;
    let _boot = crate::services::tui_o::cutover::test_override::force_boot(boot.adopted(committed));

    let confirmed = super::super::confirm_at_boot(&ProviderKind::Claude, config.tui_o.as_ref());
    assert!(
        confirmed.is_empty(),
        "boot leaves a takeover's turn to Legacy"
    );
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert!(!transcript_turns(channel));

    finish_prompt(&takeover);
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    assert!(
        transcript_turns(channel),
        "the boot task confirmed after the turn"
    );
    drop(TestConfirmation::confirmed(channel));
}

/// Polls the turn mode for up to ten seconds while the confirmation task runs.
async fn turns_within(channel: u64) -> bool {
    for _ in 0..1000 {
        if transcript_turns(channel) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    false
}

/// Herdr retires the taken execution and the task confirms; the next execution then takes the
/// same row and the process restarts, and boot confirms again with no Idle in the transcript.
#[test]
fn claude_takeover_herdr_end_outlives_the_next_execution_and_a_restart_pg() {
    let _guard = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(herdr_end_outlives_the_row());
}

async fn herdr_end_outlives_the_row() {
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        owner, pending, record, wire,
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedLookup, HostedLookupKey, HostedState, install_pending_pg,
        load_hosted_execution_pg, retire_pg,
    };
    let root = crate::config::runtime_root().unwrap();
    let root = root.as_path();
    let channel = 64_761_804;
    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_takeover(root, channel, "n-taken");
    let owner = owner(&channel.to_string());
    let key = "claude/takeover-herdr-end";
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind,
                               discord_token_hash, channel_id, hosted_execution)
         VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4)",
    )
    .bind(key)
    .bind(&owner.discord_token_hash)
    .bind(channel.to_string())
    .bind(wire(&record(&owner, "n-taken", HostedState::Bound)))
    .execute(&pool)
    .await
    .unwrap();
    let observed = || async {
        match load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(key)).await {
            HostedLookup::Found(row) => row,
            other => panic!("{other:?}"),
        }
    };
    let retired = retire_pg(&pool, &observed().await, &owner, "n-taken").await;
    assert_eq!(retired, Ok(HostedCasOutcome::Written));

    spawn_confirm_with(channel, selecting(channel), Some(pool.clone()));
    assert!(turns_within(channel).await, "the task confirms on Retired");
    drop(TestConfirmation::confirmed(channel));
    let next = pending(&owner, "n-next");
    let installed = install_pending_pg(&pool, &observed().await, next).await;
    assert_eq!(installed, Ok(HostedCasOutcome::Written));

    let config: crate::config::Config = serde_json::from_value(json!({"server": {},
        "agents": [{"id": "c", "name": "C",
            "channels": {"claude": {"id": channel.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [channel]}, "turn": {"channels": [channel]}}}))
    .unwrap();
    let boot = crate::services::tui_o::channel_policy::BootChannels::validate(&config).unwrap();
    let committed = crate::services::tui_o::channel_policy::Adoption::Committed;
    let _boot = crate::services::tui_o::cutover::test_override::force_boot(boot.adopted(committed));
    let confirmed = super::super::confirm_at_boot(&ProviderKind::Claude, config.tui_o.as_ref());
    assert!(confirmed.is_empty());
    assert!(
        turns_within(channel).await,
        "after the restart boot confirms on the kept end, the row naming only the next execution"
    );
    drop(TestConfirmation::confirmed(channel));
    pool.close().await;
    db.drop().await;
}
