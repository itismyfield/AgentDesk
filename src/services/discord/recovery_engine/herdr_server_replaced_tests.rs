//! The replaced-server hold and owner against a fresh database, the production registry and launch
//! host of a local user_default endpoint, and a socket this test listens on as the server.
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::test_support::{CHANNEL, Fx, LOGICAL, NONCE};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::ProcessStamp;
use crate::services::discord::make_shared_data_for_tests_with_storage;
use crate::services::discord::recovery_engine::herdr_row_end::owner::RowHold;
use crate::services::session_host::ServerWitness;
use crate::services::session_host::autostart::spawn::{Context, ensured_on_this_thread};
use crate::test_support::wait::{WAIT_CAP, poll_within};

#[path = "herdr_server_replaced_real_tests.rs"]
mod real;

impl Fx {
    async fn at(home: PathBuf, context: Context, runtime_root: String) -> Self {
        Self::from_home(
            home,
            context,
            runtime_root,
            make_shared_data_for_tests_with_storage,
        )
        .await
    }
}

async fn asked_since(before: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(5);
    while ensured_on_this_thread() == before && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    ensured_on_this_thread() - before
}

/// Only witnesses decide: a replaced or absent server holds (an absent one is asked for), the
/// granted server never holds, and an unjudgeable socket keeps the existing path.
#[tokio::test(flavor = "current_thread")]
async fn a_row_is_held_only_while_its_granted_server_is_replaced_or_absent_pg() {
    let fx = Fx::new(make_shared_data_for_tests_with_storage).await;
    fx.bound().await;
    let listener = UnixListener::bind(fx.socket()).unwrap();
    let current = fx.current();
    let other = ServerWitness {
        pid: current.pid + 1,
        ..current.clone()
    };
    fx.grant(other);
    assert_eq!(fx.hold().await, Some(RowHold::ServerReplaced));
    // This socket answers no hello, so its policy cannot pass; the granted server still runs.
    fx.grant(current);
    assert_eq!(fx.hold().await, None, "the granted server never holds");

    drop(listener);
    std::fs::remove_file(fx.socket()).unwrap();
    // Only a local APFS socket dir proves nothing else may start the server; elsewhere it is unknown.
    let absent = cfg!(target_os = "macos");
    let before = ensured_on_this_thread();
    let held = absent.then_some(RowHold::ServerReplaced);
    assert_eq!(fx.hold().await, held, "absent");
    assert_eq!(
        asked_since(before).await,
        usize::from(absent),
        "an absent server is asked for"
    );

    std::fs::remove_dir(fx.home.join(".config/herdr")).unwrap();
    let before = ensured_on_this_thread();
    assert_eq!(fx.hold().await, None, "a socket that cannot be judged");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ensured_on_this_thread(), before);
    fx.close().await;
}

/// The owner retires nothing until the server answering now has passed its policy read: a start
/// that was refused, or a policy that does not read, leaves the row as it was.
#[tokio::test(flavor = "current_thread")]
async fn the_owner_retires_nothing_without_the_new_server_policy_pg() {
    let fx = Fx::new(make_shared_data_for_tests_with_storage).await;
    fx.bound().await;
    let channel = ChannelId::new(CHANNEL);
    let before = fx.row().await.unwrap();
    let refused = recover(&fx.shared, &ProviderKind::Claude, channel).await;
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.starts_with("server_unavailable")),
        "{refused:?}"
    );
    let _listener = UnixListener::bind(fx.socket()).unwrap();
    let current = fx.current();
    fx.grant(ServerWitness {
        pid: current.pid + 1,
        ..current
    });
    let unread = recover(&fx.shared, &ProviderKind::Claude, channel).await;
    assert!(
        unread.as_ref().is_err_and(|e| e.starts_with("policy:")),
        "{unread:?}"
    );
    assert_eq!(fx.row().await, Some(before), "the row is kept");
    fx.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn herdr_server_replacement_failure_is_warned_pg() {
    let fx = Fx::new(make_shared_data_for_tests_with_storage).await;
    fx.bound().await;
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    // The spawned recovery runs on the thread with this capture and the fixture's host context.
    let capture = tracing::subscriber::set_default(subscriber);
    request(&fx.shared, &ProviderKind::Claude, ChannelId::new(CHANNEL));
    let channel_field = format!("channel_id={CHANNEL} ");
    let events = poll_within(
        async || {
            let logs = std::fs::read_to_string(log.path()).unwrap();
            let events: Vec<_> = logs
                .lines()
                .filter(|line| {
                    line.contains("herdr_server_replaced")
                        && line.contains(&channel_field)
                        && line.contains("server_unavailable")
                })
                .map(str::to_owned)
                .collect();
            (!events.is_empty())
                .then_some(events)
                .ok_or_else(|| format!("no server-replacement failure in {logs:?}"))
        },
        WAIT_CAP,
        "Herdr server-replacement failure log",
    )
    .await;
    drop(capture);
    fx.close().await;

    let events = events.unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].trim_start().starts_with("WARN "), "{events:?}");
    assert!(events[0].contains("provider=\"claude\""), "{events:?}");
}

/// A host that starts no server neither waits nor asks for an absent one, while a replaced
/// server still holds and the owner goes on to the policy of whatever answers.
#[tokio::test(flavor = "current_thread")]
async fn a_host_that_starts_no_server_keeps_the_existing_server_path_pg() {
    let fx = Fx::on_host(false, make_shared_data_for_tests_with_storage).await;
    fx.bound().await;
    let channel = ChannelId::new(CHANNEL);
    let before = fx.row().await.unwrap();
    fx.grant(ServerWitness {
        socket: fx.socket(),
        pid: 1,
        start: crate::services::session_host::StartIdentity::Darwin {
            seconds: 1,
            micros: 0,
        },
    });
    let asked = ensured_on_this_thread();
    assert_eq!(fx.hold().await, None, "an absent server is not waited for");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(ensured_on_this_thread(), asked, "nor asked for");
    let unread = recover(&fx.shared, &ProviderKind::Claude, channel).await;
    assert!(
        unread.as_ref().is_err_and(|e| e.starts_with("policy:")),
        "{unread:?}"
    );

    let _listener = UnixListener::bind(fx.socket()).unwrap();
    let current = fx.current();
    fx.grant(ServerWitness {
        pid: current.pid + 1,
        ..current
    });
    assert_eq!(fx.hold().await, Some(RowHold::ServerReplaced));
    let unread = recover(&fx.shared, &ProviderKind::Claude, channel).await;
    assert!(
        unread.as_ref().is_err_and(|e| e.starts_with("policy:")),
        "{unread:?}"
    );
    assert_eq!(fx.row().await, Some(before), "the row is kept");
    fx.close().await;
}
