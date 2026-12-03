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
