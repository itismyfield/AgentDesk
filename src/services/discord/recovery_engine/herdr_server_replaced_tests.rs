//! The replaced-server hold and owner against a fresh database, the production registry and launch
//! host of a local user_default endpoint, and a socket this test listens on as the server.
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::test_support::{BEFORE_CLAIM, CHANNEL, Fx, LOGICAL, NONCE};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::ProcessStamp;
use crate::services::discord::make_shared_data_for_tests_with_storage;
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
    assert_eq!(fx.hold().await, Some(()));
    // This socket answers no hello, so its policy cannot pass; the granted server still runs.
    fx.grant(current);
    assert_eq!(fx.hold().await, None, "the granted server never holds");

    drop(listener);
    std::fs::remove_file(fx.socket()).unwrap();
    // Only a local APFS socket dir proves nothing else may start the server; elsewhere it is unknown.
    let absent = cfg!(target_os = "macos");
    let before = ensured_on_this_thread();
    let held = absent.then_some(());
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

#[tokio::test(flavor = "current_thread")]
async fn an_external_session_never_starts_or_recovers_its_server_pg() {
    use crate::db::dispatched_sessions::hosted_execution::test_support::externally_owned;
    let fx = Fx::new(make_shared_data_for_tests_with_storage).await;
    let transcript = fx.home.join("projects/work/s.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    fx.insert(|record| *record = externally_owned(record, &transcript, "s"))
        .await;
    let listener = UnixListener::bind(fx.socket()).unwrap();
    let current = fx.current();
    fx.grant(ServerWitness {
        pid: current.pid + 1,
        ..current
    });
    let before = ensured_on_this_thread();
    let replaced = fx.hold().await;
    drop(listener);
    std::fs::remove_file(fx.socket()).unwrap();
    let absent = fx.hold().await;
    request(&fx.shared, &ProviderKind::Claude, ChannelId::new(CHANNEL));
    poll_within(
        async || {
            Claim::take(CHANNEL)
                .map(drop)
                .ok_or_else(|| "recovery still runs".to_owned())
        },
        WAIT_CAP,
        "Herdr server-replacement request",
    )
    .await
    .unwrap();
    assert_eq!(ensured_on_this_thread(), before, "a server was asked for");
    assert_eq!((replaced, absent), (None, None));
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

/// Five failed recoveries in a row warn once and stop the channel's requests until the
/// granted server is observed answering.
#[tokio::test(flavor = "current_thread")]
async fn herdr_server_replacement_stops_after_five_failures_until_a_success_pg() {
    let mut fx = Fx::new(make_shared_data_for_tests_with_storage).await;
    // Its own bot, so other tests' failures on the shared channel never count here.
    Arc::get_mut(&mut fx.shared).unwrap().token_hash = "capped-token".into();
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
    let capture = tracing::subscriber::set_default(subscriber);
    let lines = |needle: &str| -> Vec<String> {
        let logs = std::fs::read_to_string(log.path()).unwrap();
        logs.lines()
            .filter(|line| line.contains(needle))
            .map(str::to_owned)
            .collect()
    };
    let ask = || request(&fx.shared, &ProviderKind::Claude, ChannelId::new(CHANNEL));
    let failures_reach = async |n: usize| {
        poll_within(
            async || {
                let seen = lines("server_unavailable").len();
                (seen == n).then_some(()).ok_or(format!("{seen} failures"))
            },
            WAIT_CAP,
            "Herdr server-replacement failures",
        )
        .await
        .unwrap();
    };
    for n in 1..=5 {
        ask();
        failures_reach(n).await;
    }
    let capped = lines("herdr_server_replaced_capped");
    assert_eq!(capped.len(), 1, "{capped:?}");
    assert!(capped[0].trim_start().starts_with("WARN "), "{capped:?}");

    let before = ensured_on_this_thread();
    ask();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        ensured_on_this_thread(),
        before,
        "the sixth request asks nothing"
    );
    assert_eq!(lines("server_unavailable").len(), 5);

    let listener = UnixListener::bind(fx.socket()).unwrap();
    fx.grant(fx.current());
    assert_eq!(fx.hold().await, None, "the granted server answers");
    drop(listener);
    std::fs::remove_file(fx.socket()).unwrap();
    ask();
    failures_reach(6).await;
    assert_eq!(lines("herdr_server_replaced_capped").len(), 1);
    drop(capture);
    fx.close().await;
}

/// A fifth failure that ends between a request's cap check and its claim still
/// stops that request.
#[tokio::test(flavor = "current_thread")]
async fn a_fifth_failure_ending_before_the_claim_stops_the_request_pg() {
    let mut fx = Fx::new(make_shared_data_for_tests_with_storage).await;
    Arc::get_mut(&mut fx.shared).unwrap().token_hash = "raced-token".into();
    fx.bound().await;
    let channel = ChannelId::new(CHANNEL);
    for n in 1..=4 {
        let before = ensured_on_this_thread();
        request(&fx.shared, &ProviderKind::Claude, channel);
        assert_eq!(asked_since(before).await, 1, "failure {n} asks");
        poll_within(
            async || {
                Claim::take(CHANNEL)
                    .map(drop)
                    .ok_or_else(|| "recovery still runs".to_owned())
            },
            WAIT_CAP,
            "Herdr server-replacement failure",
        )
        .await
        .unwrap();
    }
    let shared = fx.shared.clone();
    let fifth = move || recovery_failed(&shared, &ProviderKind::Claude, channel, "fifth");
    BEFORE_CLAIM.set(Some(Box::new(fifth)));
    let before = ensured_on_this_thread();
    request(&fx.shared, &ProviderKind::Claude, channel);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(ensured_on_this_thread(), before, "a sixth recovery ran");
    fx.close().await;
}
