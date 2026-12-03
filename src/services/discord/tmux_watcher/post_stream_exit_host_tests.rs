//! The real watcher loop on Legacy and O channels: only a session the keyed host gate admits
//! is killed, and only a local tmux death ends a turn or clears its row.

use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
use crate::services::tmux_common::{session_dead_marker_path, session_temp_path};

const T0: &str = "ADK-P4B2 T0 delivered before the watcher attached";
const STREAMING: &str = "ADK-P4B2 T1 streaming when the pane dies";
const RESET: &str = "세션을 초기화했습니다";
const LEGACY_BASE: u64 = 40;
const O_BASE: u64 = 60;
const PER_GROUP: u64 = 20;

fn turn(prompt: &str, body: &str) -> String {
    format!("{}{}{}", user(prompt), said(body), stop())
}

fn o_channels() -> String {
    let ids: Vec<String> = (O_BASE..O_BASE + PER_GROUP)
        .map(|case| format!("[{},\"claude_tui\"]", 6_284_100 + case))
        .collect();
    format!("[{}]", ids.join(","))
}

/// The host evidence the `.host_kind` marker and the inflight row carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    /// No marker and no row locator.
    Local,
    /// A Herdr marker.
    Marker,
    /// A row bound to a Herdr pane.
    Locator,
    /// A row locator this build cannot read.
    UnknownLocator,
    /// A tmux marker beside a row bound to a Herdr pane.
    Conflict,
    /// A row bound to a Herdr pane that names no tmux session.
    Nameless,
}

/// A watcher attached past a delivered T0 with its row, on an O-bound session when `o`.
/// `stored` is the sessions row when `pool` is given; `exit` is the recorded exit reason.
async fn attached(
    case: u64,
    o: bool,
    host: Host,
    db: Option<(&sqlx::PgPool, Stored)>,
    exit: Option<&str>,
) -> (
    Harness,
    Option<crate::services::tui_o::cutover::test_override::TuiSessionGuard>,
) {
    let seed_text = turn("T0", T0);
    let mut h = Harness::on(case, &seed_text, db.map(|(pool, _)| pool.clone())).await;
    if let Some((pool, stored)) = db {
        let key = channel_key(&h.shared, &h.tmux);
        seed(pool, &key, &h.tmux, h.channel.get(), stored).await;
    }
    let f = seed_text.len() as u64;
    h.commit(0, f);
    let bound = o.then(|| {
        crate::services::tui_o::cutover::test_override::bind_claude_tui_session(&h.tmux, &h.path)
    });
    let marker = match host {
        Host::Marker => Some("herdr"),
        Host::Conflict => Some("tmux"),
        _ => None,
    };
    if let Some(marker) = marker {
        std::fs::write(session_temp_path(&h.tmux, "host_kind"), marker).unwrap();
    }
    if let Some(exit) = exit {
        crate::services::tmux_diagnostics::record_tmux_exit_reason(&h.tmux, exit);
    }
    let mut row = serde_json::to_value(h.row_at(f)).unwrap();
    let herdr = serde_json::json!({"host_kind": "herdr", "host_session_id": "w1", "pane": "w1-1"});
    match host {
        Host::Locator | Host::Conflict | Host::Nameless => row["host_locator"] = herdr,
        Host::UnknownLocator => {
            row["host_locator"] =
                serde_json::json!({"host_kind": "zellij", "host_session_id": "z1"})
        }
        Host::Local | Host::Marker => {}
    }
    if host == Host::Nameless {
        row["tmux_session_name"] = serde_json::Value::Null;
    }
    if row["host_locator"].is_object() {
        row["hosted_record_id"] = serde_json::json!(7);
        row["hosted_execution_nonce"] = serde_json::json!("p4b2-nonce");
        h.save(&serde_json::from_value(row).unwrap());
        assert!(
            h.row().unwrap().host_locator.is_some(),
            "the binding is stored"
        );
    }
    h.spawn(f);
    (h, bound)
}

/// Removal reasons this channel's inflight row logged.
fn removals(h: &Harness) -> Vec<String> {
    let removed = h.events("inflight state row removal");
    removed.iter().filter_map(|l| field(l, "reason")).collect()
}

#[derive(Clone, Copy, Debug)]
enum End {
    Death,
    Cancel,
}

// A streaming turn whose pane dies with no exit reason hands off and clears its row only when
// the row records no other host; otherwise the watcher keeps reading and the row stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collector_death_keeps_a_turn_bound_to_another_host() {
    if !isolated_in(
        "post_stream_exit_host_tests",
        "collector_death_keeps_a_turn_bound_to_another_host",
        &[],
    ) {
        return;
    }
    let hosts = [
        Host::Local,
        Host::Locator,
        Host::UnknownLocator,
        Host::Conflict,
        Host::Nameless,
    ];
    for (n, host) in hosts.into_iter().enumerate() {
        let (mut h, _) = attached(LEGACY_BASE + n as u64, false, host, None, None).await;
        h.append(format!("{}{}", user("T1"), said(STREAMING)).as_bytes());
        h.until("streaming preview", |h| h.showing(STREAMING)).await;
        let deferred = || Harness::logged("tmux probe deferred").len();
        let before = deferred();
        h.pane("dead");
        if host == Host::Local {
            h.exited("watcher exit").await;
            assert_eq!(removals(&h), ["clear_inflight_state"], "{host:?}");
            assert!(h.row().is_none(), "{host:?}");
            continue;
        }
        // The probe ran and deferred, and the watcher went on polling.
        h.until("deferred probe", |_| deferred() > before).await;
        let seen = crate::services::discord::tmux_watcher_now_ms();
        h.until("still polling", |h| h.heartbeat() > seen).await;
        assert!(!h.watcher_finished(), "{host:?}");
        assert!(removals(&h).is_empty(), "{host:?}");
        h.cancel();
        h.exited("watcher exit").await;
        let row = h.row().unwrap_or_else(|| panic!("{host:?}: row kept"));
        assert!(row.host_locator.is_some(), "{host:?}");
        assert!(removals(&h).is_empty(), "{host:?}");
    }
}

fn set_mode(path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

