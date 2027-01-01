#![cfg(unix)]
use crate::domain::ids::ChannelId;

use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
use crate::services::provider_hosting::ForcedHosting;
use crate::services::session_host;
use crate::services::tui_o::turn_mode::TestConfirmation;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as p5};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::time::Duration;

pub(in crate::services::chat) use crate::services::chat::input::test_fixture::canary::CanaryFixture;
use crate::services::chat::input::test_fixture::canary::{NATIVE_ID, PROMPT, TEST_BOT};

const ISOLATED_CASE: &str = "ADK_DISCORD_COMMAND_TEST_CASE";

pub(super) fn selected_case<T: Copy>(cases: &[(&str, T)]) -> Option<T> {
    let label = std::env::var_os(ISOLATED_CASE)?;
    Some(
        cases
            .iter()
            .find(|(name, _)| label == *name)
            .expect("known test case")
            .1,
    )
}

pub(super) fn assert_case_child(label: &str, command: &mut std::process::Command) {
    let output = command
        .env(ISOLATED_CASE, label)
        .output()
        .expect("run test case");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.lines().any(|line| line
                .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")),
        "{label}: {}\n{stdout}\n{stderr}",
        output.status
    );
}

pub(in crate::services::chat) async fn settled_owner_observation<T, F, Fut>(
    counter: &str,
    mut observe: F,
    transient: impl Fn(&T) -> bool,
) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let mut retries = 0;
    let observed = tokio::time::timeout(Duration::from_secs(5), async {
        for read in 0..50 {
            let sample = observe().await;
            if !transient(&sample) {
                return Some(sample);
            }
            retries += 1;
            if read + 1 < 50 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        None
    })
    .await;
    eprintln!("{counter}={retries}");
    observed
        .expect("owner observation remained transient past the bounded reread timeout")
        .expect("owner observation remained transient through the bounded reread limit")
}

#[tokio::test]
async fn native_codex_clear_commits_the_exact_old_source_end_once_pg() {
    use crate::db::dispatched_sessions::{
        hosted_execution::{HostedState, test_support as host},
        rotation_selector::{SelectorClear, capture_selector_pg, clear_selector_pg},
    };
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::tui_o::store::codex_end;
    use crate::services::turn_orchestrator::native_settlement::{
        ClearAck, ClearEvent, ClearFence, ClearHostResult, ClearHostTarget, ClearTargets,
        SelectorExpectation, SelectorResult, boot::ActivationRoot,
    };
    use std::io::Write;

    let fixture = CanaryFixture::build_with_host(Some("codex-clear-proof-node")).await;
    let shared = &fixture.shared;
    let root = fixture.root.path().canonicalize().unwrap();
    let runtime = crate::config::runtime_root().unwrap();
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let namespace = format!("codex/{}", shared.token_hash);
    let active = ActivationRoot::activate(&singleton, &root, &namespace).unwrap();
    let owners = ChannelOwners::new(active).unwrap();
    let channel = ChannelId::new(CANARY_CHANNEL);
    let owner = owners.channel(channel.get()).await.unwrap();
    let pool = shared.pg_pool.as_ref().unwrap();
    let last = p5::binding_events_since(channel.get(), 0)
        .unwrap()
        .pop()
        .unwrap();
    let nonce = last.execution_nonce.unwrap();
    let mut execution_owner = host::owner(&channel.get().to_string());
    execution_owner.provider = "codex".into();
    execution_owner
        .discord_token_hash
        .clone_from(&shared.token_hash);
    execution_owner.logical_key = CANARY_TMUX.into();
    execution_owner.owner_node = "codex-clear-proof-node".into();
    execution_owner.runtime_root = session_host::current_tmux_owner_marker();
    let mut execution = host::record(&execution_owner, &nonce, HostedState::Bound);
    execution.expected.as_mut().unwrap().binding_provider = "codex".into();
    let prompt = json!({"type":"response_item","payload":{"type":"message","role":"user",
        "content":[{"type":"input_text","text":PROMPT}]}});
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(&fixture.old_source.path)
            .unwrap(),
        "{prompt}"
    )
    .unwrap();
    let (row, locator): (i64, String) =
        sqlx::query_as("SELECT id, session_key FROM sessions WHERE channel_id=$1")
            .bind(channel.get().to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE id=$1")
        .bind(row)
        .bind(host::wire(&execution))
        .execute(pool)
        .await
        .unwrap();
    let selector = capture_selector_pg(
        pool,
        row,
        "codex",
        &shared.token_hash,
        &channel.get().to_string(),
        Some((&nonce, Some(NATIVE_ID))),
    )
    .await
    .unwrap()
    .unwrap();
    let target = ClearHostTarget {
        row,
        locator,
        execution: execution.clone(),
    };
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&ProviderKind::Codex);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let (queue, settled) = mailbox
        .v2_request(move |slot| {
            slot.as_mut()
                .unwrap()
                .capture_native_clear(&persistence, channel, |_| true)
        })
        .await
        .unwrap();
    let targets = ClearTargets {
        originals: queue.originals(),
        settled,
        markers: queue.markers(),
        ..Default::default()
    };
    let request = uuid::Uuid::new_v4();
    {
        let mut state = owner.lock().await;
        let fence = ClearFence {
            request,
            epoch: state.settlement().epoch(),
            revision: state.settlement().revision(),
            episode: None,
            targets: targets.clone(),
            queue: Some(queue),
            selector: SelectorExpectation::Captured(serde_json::to_value(&selector).unwrap()),
            host: Some(target.clone()),
        };
        state
            .commit_clear(ClearEvent::Fence(Box::new(fence)))
            .await
            .unwrap();
        let permit = state.settlement().clear_permit().unwrap();
        state
            .commit_clear(ClearEvent::Ack(permit, ClearAck::Removed(targets)))
            .await
            .unwrap();
        assert_eq!(
            clear_selector_pg(pool, &selector, request).await.unwrap(),
            SelectorClear::Cleared
        );
        state
            .commit_clear(ClearEvent::Ack(
                permit,
                ClearAck::Selector(SelectorResult::Reset),
            ))
            .await
            .unwrap();
    }
    execution.state = HostedState::Retired;
    sqlx::query("UPDATE sessions SET hosted_execution=$2 WHERE id=$1")
        .bind(row)
        .bind(host::wire(&execution))
        .execute(pool)
        .await
        .unwrap();
    use super::native::settlement::commit_verified_clear_host;
    let _transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .unwrap();
    assert!(codex_end::read(&runtime, channel.get()).unwrap().is_empty());
    let mut wrong = target.clone();
    wrong.execution.execution_nonce = "another-execution".into();
    assert!(
        commit_verified_clear_host(
            shared,
            channel,
            &owner,
            request,
            ClearHostResult::ExactEnd(Box::new(wrong))
        )
        .await
        .is_err()
    );
    assert!(codex_end::read(&runtime, channel.get()).unwrap().is_empty());
    let exact = ClearHostResult::ExactEnd(Box::new(target));
    commit_verified_clear_host(shared, channel, &owner, request, exact.clone())
        .await
        .unwrap();
    let records = codex_end::read(&runtime, channel.get()).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].source, fixture.old_source);
    assert_eq!(records[0].execution_nonce, nonce);
    assert_eq!(records[0].binding_seq, last.seq);
    assert!(records[0].successor.is_none());
    commit_verified_clear_host(shared, channel, &owner, request, exact)
        .await
        .unwrap();
    assert_eq!(codex_end::read(&runtime, channel.get()).unwrap(), records);
    assert!(
        owner
            .lock()
            .await
            .settlement()
            .clear_fence()
            .unwrap()
            .confirmed()
    );
}
