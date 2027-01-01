use super::*;
use crate::services::turn_summary_line::{Footer, Outcome, render as render_footer};

fn render(
    outcome: Outcome,
    elapsed_ms: Option<u64>,
    context_pct: Option<u8>,
    quota: Option<Quota>,
) -> String {
    render_footer(
        outcome,
        Footer {
            elapsed_ms,
            context_pct,
            quota,
            ..Footer::default()
        },
    )
}

fn codex(data: &str, now: DateTime<Utc>) -> Option<Quota> {
    buckets(data, now, false)
}
use serde_json::json;

#[cfg(unix)]
#[test]
fn first_launch_after_boot_compares_the_account_it_started_with() {
    use crate::config::{TestEnvVarGuard, test_env_lock::acquire_shared_test_env_lock};
    use crate::domain::provider::ProviderKind;
    if isolated_cswap_fixture(
        concat!(
            module_path!(),
            "::first_launch_after_boot_compares_the_account_it_started_with"
        ),
        false,
    ) {
        return;
    }
    let _lock = acquire_shared_test_env_lock();
    let cswap = std::path::PathBuf::from(std::env::var_os("AGENTDESK_CSWAP_PATH").unwrap());
    let _unset = TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CSWAP_PATH");
    let mut dirs = vec![cswap.parent().unwrap().to_path_buf()];
    dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let path = std::env::join_paths(dirs).unwrap();
    let _path = TestEnvVarGuard::set_value_after_shared_test_env_lock("PATH", &path);
    let overlay = ProviderAuthOverlay::default_for(ProviderKind::Claude);
    record_launch(Some(12_532), overlay).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let changed = || runtime.block_on(claude_account_changed(12_532));
    assert_eq!(changed(), Some(false));
    let switched = json!({"activeAccountNumber":3,"accounts":[]}).to_string();
    std::fs::write(cswap.with_extension("json"), switched).unwrap();
    assert_eq!(changed(), Some(true));
    assert_ne!(runtime.block_on(claude_account_changed(12_533)), Some(true));
}

#[cfg(unix)]
#[test]
fn statusline_quota_reaches_o_summary_when_cswap_usage_is_429() {
    use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};
    use crate::services::tui_o::writer::pieces::{Derived, SummaryInputs, UnitDeriver};
    use sha2::{Digest, Sha256};

    if isolated_cswap_fixture(
        concat!(
            module_path!(),
            "::statusline_quota_reaches_o_summary_when_cswap_usage_is_429"
        ),
        true,
    ) {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(CswapService::global().list_accounts("fixture".into(), None))
        .unwrap();
    let usage_429 = CswapService::global()
        .cached_accounts_for_summary()
        .unwrap();
    assert_eq!(
        usage_429.accounts[0].extra["usageError"],
        "429 usage-endpoint budget reached; backing off"
    );
    assert!(usage_429.accounts[0].usage_age_seconds.unwrap() >= 51.0 * 60.0);
    assert_eq!(claude(&usage_429, Utc::now()), None);

    let session = uuid::Uuid::new_v4().to_string();
    let root = std::env::temp_dir().join("agentdesk-claude-rate-limits");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("{:x}.json", Sha256::digest(session.as_bytes())));
    let started = Utc::now();
    let five_reset = started + chrono::Duration::hours(5);
    let seven_reset = started + chrono::Duration::days(7);
    std::fs::write(
        &path,
        json!({
            "session_id": session,
            "rate_limits": {
                "five_hour": {"used_percentage": 23.6, "resets_at": five_reset.timestamp()},
                "seven_day": {"used_percentage": 61, "resets_at": seven_reset.timestamp()}
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut deriver =
        UnitDeriver::new(7_319_001, ShadowProvider::Claude).with_turn_summary(SummaryInputs {
            turn_marks: Default::default(),
            disposed: Default::default(),
            context_window: None,
        });
    let row = |value: Value| CapturedRecord {
        start: 0,
        end: 1,
        line: serde_json::to_vec(&value).unwrap(),
    };
    deriver.derive(&row(json!({"type":"user", "sessionId":session,
        "timestamp":started.to_rfc3339(), "message":{"content":"request"}})));
    deriver.derive(&row(json!({"type":"assistant", "sessionId":session,
        "timestamp":started.to_rfc3339(), "uuid":"statusline-answer", "apiBlockIndex":0,
        "message":{"id":"statusline-answer", "content":[{"type":"text","text":"answer"}]}})));
    let work = deriver.derive(&row(json!({"type":"system", "subtype":"stop_hook_summary",
        "sessionId":session, "timestamp":(started+chrono::Duration::seconds(2)).to_rfc3339()})));
    let lines = work
        .iter()
        .filter_map(|work| match work {
            Derived::Piece(piece) => Some(piece.payload.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let expected = format!(
        "-# ⏱️ 2초 ({})\n-# 5h 24% (4h 59m, {}) · 7d 61% (6d 23h, {})",
        (started + chrono::Duration::seconds(2))
            .with_timezone(&chrono_tz::Asia::Seoul)
            .format(
                if started.with_timezone(&chrono_tz::Asia::Seoul).date_naive()
                    == (started + chrono::Duration::seconds(2))
                        .with_timezone(&chrono_tz::Asia::Seoul)
                        .date_naive()
                {
                    "%H:%M"
                } else {
                    "%m/%d %H:%M"
                }
            ),
        five_reset
            .with_timezone(&chrono_tz::Asia::Seoul)
            .format("%H:%M"),
        seven_reset
            .with_timezone(&chrono_tz::Asia::Seoul)
            .format("%m/%d %H:%M")
    );
    let _ = std::fs::remove_file(&path);
    assert_eq!(
        lines,
        vec![expected.as_str()],
        "fresh session statusline must survive cswap 429"
    );
}

#[cfg(unix)]
#[test]
fn restarted_named_claude_does_not_borrow_default_fable() {
    use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};
    use crate::services::tui_o::writer::pieces::{Derived, SummaryInputs, UnitDeriver};

    if isolated_cswap_fixture(
        concat!(
            module_path!(),
            "::restarted_named_claude_does_not_borrow_default_fable"
        ),
        false,
    ) {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(CswapService::global().list_accounts("fixture".into(), None))
        .unwrap();
    let now = Utc::now();
    let account = CswapService::global()
        .cached_accounts_for_summary()
        .unwrap();
    assert_eq!(
        claude(&account, now)
            .unwrap()
            .fable_seven_day
            .unwrap()
            .percent,
        87
    );
    publish(
        "claude",
        "named-a",
        &json!({"buckets":[
            {"name":"7d Fable","used":22,"limit":100,"reset":now.timestamp()+604800}
        ]})
        .to_string(),
        now.timestamp(),
    );

    let session = uuid::Uuid::new_v4().to_string();
    let root = crate::services::claude_tui::hook_bundle::statusline::record_dir();
    std::fs::create_dir_all(&root).unwrap();
    let path = crate::services::claude_tui::hook_bundle::statusline::record_path(&root, &session);
    std::fs::write(
        path,
        json!({
            "session_id":session, "rate_limits":{
                "five_hour":{"used_percentage":24,"resets_at":now.timestamp()+18000},
                "seven_day":{"used_percentage":61,"resets_at":now.timestamp()+604800}
            }
        })
        .to_string(),
    )
    .unwrap();
    let logical = format!("footer-{}", uuid::Uuid::new_v4());
    let summarize = |id: &str| {
        let mut deriver =
            UnitDeriver::new(7_319_004, ShadowProvider::Claude).with_turn_summary(SummaryInputs {
                turn_marks: Default::default(),
                disposed: Default::default(),
                context_window: None,
            });
        let mut derive = |value: Value| {
            deriver.derive_with_session(
                &CapturedRecord {
                    start: 0,
                    end: 1,
                    line: serde_json::to_vec(&value).unwrap(),
                },
                crate::services::tui_o::shadow::IDENTITY_VERSION,
                || Some(logical.clone()),
            )
        };
        derive(json!({"type":"user","sessionId":session,
            "timestamp":now.to_rfc3339(),"message":{"content":"request"}}));
        derive(json!({"type":"assistant","sessionId":session,
            "timestamp":now.to_rfc3339(),"uuid":id,"apiBlockIndex":0,
            "message":{"id":id,"content":[{"type":"text","text":"answer"}]}}));
        let terminal = derive(json!({"type":"system","subtype":"stop_hook_summary",
            "sessionId":session,"timestamp":(now+chrono::Duration::seconds(2)).to_rfc3339()}));
        let [Derived::Piece(footer)] = terminal.as_slice() else {
            panic!("{terminal:?}")
        };
        assert!(
            footer.payload.contains("\n-# 5h 24% ("),
            "{}",
            footer.payload
        );
        assert!(footer.payload.contains(" · 7d 61%"), "{}", footer.payload);
        footer.payload.clone()
    };
    let unknown = summarize("unknown-owner");
    assert!(!unknown.contains("Fable"), "{unknown}");
    use crate::services::tmux_common::write_claude_session_auth;
    write_claude_session_auth(&logical, "successor-session", "named-a").unwrap();
    assert!(!summarize("different-session").contains("Fable"));
    write_claude_session_auth(&logical, &session, "named-a").unwrap();
    let restored = summarize("restored-owner");
    assert!(
        restored.contains(" · 7d 61% · Fable 7d 22% (6d 23h, "),
        "{restored}"
    );
}

#[cfg(unix)]
fn isolated_cswap_fixture(name: &str, rate_limited: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let name = name
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap();
    const CHILD: &str = "ADK_STATUSLINE_CSWAP_429_TEST";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return false;
    }
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("tmp")).unwrap();
    std::fs::create_dir(root.path().join(".claude")).unwrap();
    std::fs::write(root.path().join("config.yaml"), "server: {}\n").unwrap();
    let executable = root.path().join("cswap");
    std::fs::write(&executable, "#!/bin/sh\ncat \"$0.json\"\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let at = Utc::now();
    let fetched = if rate_limited {
        at - chrono::Duration::minutes(51)
    } else {
        at
    };
    std::fs::write(executable.with_extension("json"), json!({
        "activeAccountNumber":2,"accounts":[{
            "number":2,"active":true,"usageStatus":"ok",
            "usageFetchedAt":fetched.to_rfc3339(),
            "usageError":"429 usage-endpoint budget reached; backing off",
            "usage":{"fiveHour":{"pct":15,"resetsAt":(at+chrono::Duration::hours(5)).to_rfc3339()},
                "scoped":[{"name":"Fable","pct":87,"resetsAt":(at+chrono::Duration::days(7)).to_rfc3339()}]}
        }]
    }).to_string()).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name)
        .env("AGENTDESK_CSWAP_PATH", executable)
        .env("HOME", root.path())
        .env("CLAUDE_CONFIG_DIR", root.path().join(".claude"))
        .env("TMPDIR", root.path().join("tmp"))
        .env("AGENTDESK_ROOT_DIR", root.path())
        .env("AGENTDESK_CONFIG", root.path().join("config.yaml"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout.contains("test result: ok. 1 passed; 0 failed; 0 ignored;"),
        "isolated cached cswap 429 test failed:\n{stdout}\n{stderr}"
    );
    true
}

pub(super) fn now() -> DateTime<Utc> {
    "2026-10-23T00:00:00Z".parse().unwrap()
}

pub(super) fn accounts() -> ClaudeAccountsResponse {
    let account = |number, active, pct| {
        serde_json::from_value(json!({
            "number":number,"active":active,"usageStatus":"ok",
            "usageFetchedAt":"2026-10-22T23:59:00Z",
            "usage":{"fiveHour":{"pct":pct,"resetsAt":"2026-10-23T02:30:00Z"},
                     "sevenDay":{"pct":38,"resetsAt":"2026-10-27T07:00:00Z"}}
        }))
        .unwrap()
    };
    ClaudeAccountsResponse {
        schema_version: 1,
        status: ClaudeAccountsStatus::Ok,
        hostname: "isolated".into(),
        instance_id: None,
        fetched_at: now(),
        served_at: now(),
        cache_ttl_seconds: 60,
        usage_data_stale: false,
        stale_reason: None,
        active_account_number: Some(2),
        accounts: vec![account(1, false, 90), account(2, true, 15)],
    }
}

fn data(percent: u8) -> String {
    json!({"buckets":[
        {"name":"5h","used":percent,"limit":100,"reset":now().timestamp()+9000},
        {"name":"7d","used":38,"limit":100,"reset":1793084400_i64}
    ]})
    .to_string()
}

#[test]
fn claude_missing_stale_and_ambiguous_accounts_never_supply_a_quota() {
    let base = accounts();
    let mut cases = Vec::new();
    let mut absent = base.clone();
    absent.accounts.clear();
    cases.push(absent);
    let mut wrong = base.clone();
    wrong.active_account_number = Some(1);
    cases.push(wrong);
    let mut ambiguous = base.clone();
    ambiguous.accounts[0].active = true;
    cases.push(ambiguous);
    let mut inactive = base.clone();
    inactive.accounts[1].active = false;
    cases.push(inactive);
    let mut old_cache = base.clone();
    old_cache.fetched_at -= chrono::Duration::seconds(901);
    cases.push(old_cache);
    let mut future = base.clone();
    future.fetched_at += chrono::Duration::milliseconds(1);
    cases.push(future);
    let mut old_usage = base.clone();
    old_usage.accounts[1].usage_fetched_at =
        Some((now() - chrono::Duration::seconds(901)).to_rfc3339());
    cases.push(old_usage);
    let mut stale = base.clone();
    stale.usage_data_stale = true;
    cases.push(stale);
    let mut failed = base.clone();
    failed.accounts[1].usage_status = Some("error".into());
    cases.push(failed);
    let mut missing = base;
    missing.accounts[1].usage = None;
    cases.push(missing);
    for response in cases {
        assert_eq!(claude(&response, now()), None, "{response:?}");
    }
}

#[test]
fn claude_usage_age_includes_cache_residence_and_expires_after_fifteen_minutes() {
    let mut response = accounts();
    response.fetched_at -= chrono::Duration::seconds(10);
    response.accounts[1].usage_fetched_at = None;
    response.accounts[1].usage_age_seconds = Some(890.0);
    assert!(claude(&response, now()).is_some());
    assert_eq!(
        claude(&response, now() + chrono::Duration::milliseconds(1)),
        None
    );
    for age in [None, Some(f64::NAN), Some(f64::INFINITY), Some(-11.0)] {
        response.accounts[1].usage_age_seconds = age;
        assert_eq!(claude(&response, now()), None);
    }
    response.accounts[1].usage_fetched_at =
        Some((now() - chrono::Duration::seconds(900)).to_rfc3339());
    assert!(claude(&response, now()).is_some());
    assert_eq!(
        claude(&response, now() + chrono::Duration::milliseconds(1)),
        None
    );
}

#[test]
fn quota_windows_need_valid_percent_and_a_future_reset() {
    for percent in [f64::NAN, f64::INFINITY, -1.0, 101.0] {
        assert_eq!(
            Window::new(percent, now() + chrono::Duration::hours(1), now()),
            None
        );
    }
    assert_eq!(Window::new(15.0, now(), now()), None);
    assert_eq!(
        Window::new(15.0, now() - chrono::Duration::seconds(1), now()),
        None
    );
    let mut response = accounts();
    response.accounts[1]
        .usage
        .as_mut()
        .unwrap()
        .five_hour
        .as_mut()
        .unwrap()
        .pct = None;
    let line = render(
        Outcome::Completed,
        Some(1000),
        None,
        claude(&response, now()),
    );
    assert_eq!(line, "-# ⏱️ 1초\n-# 7d 38% (4d 7h, 10/27 16:00)");
}

fn cache() -> RwLock<Cache> {
    RwLock::new(Cache {
        quotas: BTreeMap::from([
            (
                ("codex".into(), "default".into()),
                (now(), codex(&data(90), now()).unwrap()),
            ),
            (
                ("codex".into(), "named".into()),
                (now(), codex(&data(15), now()).unwrap()),
            ),
        ]),
        profiles: BTreeMap::from([(
            ("codex".into(), 42),
            Selection {
                at: now(),
                profile: "named".into(),
                default_claude_account: None,
                launched_account: None,
            },
        )]),
        antigravity: None,
    })
}

#[test]
fn codex_requires_the_selected_profile_and_a_fresh_cache() {
    let cache = cache();
    let quota = cached_codex(&cache, 42, Selected::Before(now()), now()).unwrap();
    assert_eq!(quota.five_hour.unwrap().percent, 15);
    assert_eq!(
        cached_codex(&cache, 43, Selected::Before(now()), now()),
        None
    );
    assert_eq!(
        cached_codex(
            &cache,
            42,
            Selected::Before(now() - chrono::Duration::milliseconds(1)),
            now()
        ),
        None
    );
    assert!(
        cached_codex(
            &cache,
            42,
            Selected::Before(now()),
            now() + chrono::Duration::seconds(900)
        )
        .is_some()
    );
    assert_eq!(
        cached_codex(
            &cache,
            42,
            Selected::Before(now()),
            now() + chrono::Duration::seconds(901)
        ),
        None
    );
    cache
        .write()
        .unwrap()
        .quotas
        .remove(&("codex".into(), "named".into()));
    assert_eq!(
        cached_codex(&cache, 42, Selected::Before(now()), now()),
        None
    );
    assert_eq!(
        snapshot(
            "unsupported",
            42,
            Some(Selected::Before(now())),
            None,
            None,
            true
        )
        .quota,
        None
    );
}

#[test]
fn codex_incomplete_duplicate_and_unrelated_windows_are_not_zero_percent() {
    for buckets in [
        json!([]),
        json!([{"name":"5h","limit":100,"reset":1793084400_i64}]),
        json!([{"name":"5h","used":0,"limit":0,"reset":1793084400_i64}]),
        json!([{"name":"5h","used":0,"limit":100,"reset":0}]),
        json!([{"name":"1d","used":0,"limit":100,"reset":1793084400_i64}]),
        json!([{"name":"5h","used":1,"limit":100,"reset":1793084400_i64},
               {"name":"5h","used":2,"limit":100,"reset":1793084400_i64}]),
    ] {
        assert_eq!(codex(&json!({"buckets":buckets}).to_string(), now()), None);
    }
    let quota = codex(
        &json!({"buckets":[
            {"name":"5h","used":0,"limit":100,"reset":now().timestamp()+9000}
        ]})
        .to_string(),
        now(),
    );
    assert_eq!(
        render(Outcome::Completed, Some(1000), None, quota),
        "-# ⏱️ 1초\n-# 5h 0% (2h 30m, 11:30)"
    );
}

#[test]
fn contended_quota_cache_still_renders_without_waiting_for_its_writer() {
    let cache = std::sync::Arc::new(cache());
    let guard = cache.write().unwrap();
    let (sent, received) = std::sync::mpsc::channel();
    let reader = cache.clone();
    let thread = std::thread::spawn(move || {
        let quota = cached_codex(&reader, 42, Selected::Before(now()), now());
        sent.send(render(Outcome::Completed, Some(1000), None, quota))
            .unwrap();
    });
    let delivered_while_locked = received.recv_timeout(std::time::Duration::from_secs(1));
    drop(guard);
    thread.join().unwrap();
    assert!(
        delivered_while_locked.is_ok(),
        "summary waited for the quota writer"
    );
    assert_eq!(delivered_while_locked.unwrap(), "-# ⏱️ 1초");
}

#[test]
fn recorded_profile_and_collected_quota_reach_the_o_summary_boundary() {
    use crate::domain::provider::ProviderKind;
    use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};
    use crate::services::tui_o::writer::pieces::{Derived, SummaryInputs, UnitDeriver};
    let channel = 7_271_001;
    let mut overlay = ProviderAuthOverlay::default_for(ProviderKind::Codex);
    overlay.profile_id = "summary-boundary-isolated".into();
    assert_eq!(
        record_launch(Some(channel), overlay.clone()),
        Ok(overlay.clone())
    );
    let started = Utc::now();
    let collected = json!({"buckets":[
        {"name":"5h","used":15,"limit":100,"reset":started.timestamp()+18000},
        {"name":"7d","used":38,"limit":100,"reset":started.timestamp()+604800}
    ]})
    .to_string();
    publish(
        "codex",
        &overlay.profile_id,
        &collected,
        started.timestamp(),
    );
    let mut derive =
        UnitDeriver::new(channel, ShadowProvider::Codex).with_turn_summary(SummaryInputs {
            turn_marks: Default::default(),
            disposed: Default::default(),
            context_window: None,
        });
    let row = |value: Value| CapturedRecord {
        start: 0,
        end: 1,
        line: serde_json::to_vec(&value).unwrap(),
    };
    derive.derive(&row(
        json!({"type":"event_msg","timestamp":started.to_rfc3339(),
        "payload":{"type":"task_started","turn_id":"isolated"}}),
    ));
    derive.derive(&row(json!({"type":"response_item","payload":{
        "type":"message","role":"assistant","id":"answer","content":[{"type":"output_text","text":"body"}]}})));
    let work = derive.derive(&row(json!({"type":"event_msg",
        "timestamp":(started+chrono::Duration::seconds(2)).to_rfc3339(),
        "payload":{"type":"task_complete","turn_id":"isolated"}})));
    let lines = work
        .iter()
        .filter_map(|work| match work {
            Derived::Piece(piece) => Some(piece.payload.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("-# ⏱️ 2초 ("), "{lines:?}");
    assert!(
        !lines[0].contains('\n'),
        "unbound O footer leaked quota: {lines:?}"
    );

    let legacy = || {
        snapshot(
            "codex",
            channel,
            Some(Selected::Before(started)),
            None,
            None,
            true,
        )
        .quota
    };
    let line = render(Outcome::Completed, Some(2_000), None, legacy());
    assert!(line.contains("\n-# 5h 15% ("), "{line}");
    assert!(line.contains(" · 7d 38% ("), "{line}");
    publish("codex", &overlay.profile_id, "{}", started.timestamp());
    assert_eq!(legacy(), None);
}

#[test]
fn claude_fable_scoped_window_supplements_the_fresh_session_quota() {
    let session = claude(&accounts(), now());
    let mut response = accounts();
    response.accounts[1].usage.as_mut().unwrap().extra.insert(
        "scoped".into(),
        json!([
            {"name":"Other","pct":87,"resetsAt":"2026-10-27T07:00:00Z"},
            {"name":"Fable","pct":47.6,"resetsAt":"2026-10-27T23:45:00Z"},
        ]),
    );
    let account = claude(&response, now());
    assert_eq!(
        render(
            Outcome::Completed,
            Some(1000),
            None,
            merge_claude(session, account)
        ),
        "-# ⏱️ 1초\n-# 5h 15% (2h 30m, 11:30) · 7d 38% (4d 7h, 10/27 16:00) · Fable 7d 48% (4d 23h, 10/28 08:45)"
    );
    response.usage_data_stale = true;
    assert_eq!(merge_claude(session, claude(&response, now())), session);
}

#[test]
fn fable_bucket_is_available_for_claude_profiles_and_ignored_for_codex() {
    let data = json!({"buckets":[
        {"name":"7d Fable","used":22,"limit":100,"reset":1793084400_i64}
    ]})
    .to_string();
    assert_eq!(codex(&data, now()), None);
    assert_eq!(
        render_footer(
            Outcome::Completed,
            Footer {
                ended: Some(now()),
                quota: buckets(&data, now(), true),
                ..Footer::default()
            }
        ),
        "-# ✅ 완료 (09:00)\n-# Fable 7d 22% (4d 7h, 10/27 16:00)"
    );
}

#[test]
fn same_minute_neighbours_share_one_reset_counted_from_the_fixed_now() {
    let line = |resets: [i64; 3]| {
        let rows = ["5h", "7d", "7d Fable"].into_iter().zip(resets).map(|(name, reset)| {
            json!({"name":name, "used":0, "limit":100, "reset":now().timestamp() + reset})
        });
        let data = json!({"buckets": rows.collect::<Vec<_>>()}).to_string();
        let quota = buckets(&data, now(), true);
        render(Outcome::Completed, Some(1000), None, quota)
    };
    assert_eq!(
        line([86_399, 86_400, 86_459]),
        "-# ⏱️ 1초\n-# 5h 0% (23h 59m, 08:59) · 7d 0% · Fable 7d 0% (1d 0h, 10/24 09:00)"
    );
    assert_eq!(
        line([3_600, 86_340, 86_400]),
        "-# ⏱️ 1초\n-# 5h 0% (1h 0m, 10:00) · 7d 0% (23h 59m, 10/24 08:59) · Fable 7d 0% (1d 0h, 10/24 09:00)"
    );
}

#[cfg(unix)]
#[test]
fn default_claude_fills_windows_from_usage_whose_weekly_reset_matches_the_session() {
    use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};
    use crate::services::tui_o::shadow::{CapturedRecord, IDENTITY_VERSION, ShadowProvider};
    use crate::services::tui_o::writer::pieces::{Derived, SummaryInputs, UnitDeriver};
    let (now, session) = (Utc::now(), uuid::Uuid::new_v4().to_string());
    let (logical, week) = (format!("footer-{session}"), now.timestamp() + 519_634);
    crate::services::tmux_common::write_claude_session_auth(&logical, &session, "default").unwrap();
    let path = record_path(&record_dir(), &session);
    std::fs::create_dir_all(record_dir()).unwrap();
    let footer = |account_week: i64| {
        let limits = json!({"seven_day":{"used_percentage":91,"resets_at":week}});
        let record = json!({"session_id":session,"rate_limits":limits});
        std::fs::write(&path, record.to_string()).unwrap();
        let usage = json!({"buckets":[{"name":"5h","used":40,"limit":100,"reset":week-500_000},
            {"name":"7d","used":91,"limit":100,"reset":account_week},
            {"name":"7d Fable","used":12,"limit":100,"reset":account_week}]});
        publish("claude", "default", &usage.to_string(), now.timestamp());
        let mut deriver =
            UnitDeriver::new(8_141_001, ShadowProvider::Claude).with_turn_summary(SummaryInputs {
                turn_marks: Default::default(),
                disposed: Default::default(),
                context_window: None,
            });
        let at = |seconds| (now + chrono::Duration::seconds(seconds)).to_rfc3339();
        let rows = [
            json!({"type":"user","sessionId":session,"timestamp":at(0),
                "message":{"content":"request"}}),
            json!({"type":"assistant","sessionId":session,"timestamp":at(0),"uuid":"answer",
                "apiBlockIndex":0,"message":{"id":"answer","content":[{"type":"text","text":"a"}]}}),
            json!({"type":"system","subtype":"stop_hook_summary","sessionId":session,"timestamp":at(2)}),
        ];
        let work = rows.map(|row| {
            let line = serde_json::to_vec(&row).unwrap();
            let record = CapturedRecord {
                start: 0,
                end: 1,
                line,
            };
            deriver.derive_with_session(&record, IDENTITY_VERSION, || Some(logical.clone()))
        });
        let [Derived::Piece(piece)] = work[2].as_slice() else {
            panic!("{work:?}")
        };
        piece.payload.clone()
    };
    let (matched, other) = (footer(week + 30), footer(week + 3600));
    publish("claude", "default", "{}", now.timestamp());
    let _ = std::fs::remove_file(&path);
    for wanted in ["\n-# 5h 40% (", " · 7d 91%", " · Fable 7d 12% ("] {
        assert!(matched.contains(wanted), "{matched}");
    }
    assert!(
        other.contains("\n-# 7d 91% (") && !other.contains("Fable"),
        "{other}"
    );
}

#[test]
fn antigravity_idle_windows_allow_auto_without_inventing_footer_resets() {
    use super::antigravity::{Sample, any_model_has_capacity, model_has_capacity, publish};
    let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let account = Some("default");
    let mut buckets = [
        json!({"name":"7d Claude·GPT","used":0,"limit":100,"reset":null}),
        json!({"name":"5h Claude·GPT","used":0,"limit":100,"reset":null}),
        json!({"name":"5h Gemini","used":0,"limit":100,"reset":null}),
        json!({"name":"7d Gemini","used":70,"limit":100,"reset":now.timestamp()+5400}),
    ];
    publish(account, Some(&buckets), now);
    let gemini = "gemini-3.8-pro";
    assert!(any_model_has_capacity(80, now));
    assert!(model_has_capacity(gemini, 80, now));
    assert!(model_has_capacity("gpt-5.3", 80, now));
    assert!(!model_has_capacity(gemini, 70, now));
    assert!(!any_model_has_capacity(
        80,
        now + chrono::Duration::minutes(16)
    ));
    let sample = Sample::observed(account, Some(&buckets), now).unwrap();
    assert!(sample.for_prompt(account, Some("gpt-5.3"), now).is_none());
    let footer = sample.for_prompt(account, Some(gemini), now).unwrap();
    assert!(footer.five_hour.is_none());
    assert!(footer.seven_day.is_some());
    assert!(!model_has_capacity("unknown-1", 80, now));
    publish(Some("other"), Some(&buckets), now);
    assert!(!any_model_has_capacity(80, now));
    buckets[0]["used"] = json!(29);
    publish(account, Some(&buckets), now);
    assert!(!model_has_capacity("gpt-5.3", 29, now));
    buckets[0]["used"] = json!(null);
    buckets[3]["used"] = json!(100);
    buckets[3]["reset"] = json!(now.timestamp() + 1);
    publish(account, Some(&buckets), now);
    assert!(!any_model_has_capacity(80, now));
    assert!(model_has_capacity(
        gemini,
        80,
        now + chrono::Duration::seconds(1)
    ));
    publish(account, None, now);
}

#[test]
fn antigravity_footer_requires_both_account_witnesses_and_the_used_model_group() {
    use super::antigravity::Sample;
    use crate::services::turn_summary_line::{Footer, Outcome, render};
    use chrono::Duration;

    let observed = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let reset = observed.timestamp() + 5_400;
    let buckets = [
        json!({"name":"5h Gemini","used":12,"limit":100,"reset":reset}),
        json!({"name":"7d Gemini","used":24,"limit":100,"reset":reset}),
        json!({"name":"5h Claude·GPT","used":61,"limit":100,"reset":reset}),
        json!({"name":"7d Claude·GPT","used":83,"limit":100,"reset":reset}),
    ];
    let account = "provider-account-a";
    let sample = Sample::observed(Some(account), Some(&buckets), observed).unwrap();
    assert!(sample.has_capacity(Some("gemini-3.8-pro"), 80, observed));
    assert!(!sample.has_capacity(Some("claude-sonnet-4-6"), 80, observed));
    let partial = Sample::observed(Some(account), Some(&buckets[..1]), observed).unwrap();
    assert!(!partial.has_capacity(Some("gemini-3.8-pro"), 100, observed));
    let mut exhausted = buckets.clone();
    exhausted[0]["used"] = json!(100);
    let exhausted = Sample::observed(Some(account), Some(&exhausted), observed).unwrap();
    assert!(!exhausted.has_capacity(Some("gemini-3.8-pro"), 100, observed));
    assert!(exhausted.has_capacity(Some("gpt-5.3"), 100, observed));
    let footer = |outcome, model, now| {
        render(
            outcome,
            Footer {
                elapsed_ms: Some(1000),
                quota: sample.for_prompt(Some(account), Some(model), now),
                ..Footer::default()
            },
        )
    };

    let gemini = footer(Outcome::Completed, "gemini-3.8-pro", observed);
    assert!(gemini.contains("\n-# 5h 12% · 7d 24% ("), "{gemini}");
    let claude = footer(Outcome::Completed, "claude-sonnet-4-6", observed);
    assert!(claude.contains("\n-# 5h 61% · 7d 83% ("), "{claude}");
    assert_eq!(footer(Outcome::Completed, "gpt-5.3", observed), claude);

    let edge = observed + Duration::minutes(15);
    assert!(
        sample
            .for_prompt(Some(account), Some("gemini-3.8-pro"), edge)
            .is_some()
    );
    for (subject, model, now) in [
        (None, Some("gemini-3.8-pro"), observed),
        (Some("other-account"), Some("gemini-3.8-pro"), observed),
        (Some(account), None, observed),
        (Some(account), Some("antigravity-default"), observed),
        (Some(account), Some("gemini-"), observed),
        (
            Some(account),
            Some("gemini-3.8-pro"),
            edge + Duration::milliseconds(1),
        ),
        (
            Some(account),
            Some("gemini-3.8-pro"),
            observed - Duration::milliseconds(1),
        ),
    ] {
        assert_eq!(sample.for_prompt(subject, model, now), None);
    }
    assert!(Sample::observed(None, Some(&buckets), observed).is_none());
    assert!(Sample::observed(Some(account), None, observed).is_none());
    for outcome in [Outcome::Cancelled, Outcome::Failed] {
        let text = footer(outcome, "gemini-3.8-pro", observed);
        assert!(!text.contains("5h") && !text.contains("7d"), "{text}");
    }

    let other_group_only = Sample::observed(Some(account), Some(&buckets[2..]), observed).unwrap();
    assert_eq!(
        other_group_only.for_prompt(Some(account), Some("gemini-3.8-pro"), observed),
        None
    );
    let expired = observed - Duration::minutes(2);
    let reset = observed.timestamp();
    let ended = [json!({"name":"5h Gemini","used":12,"limit":100,"reset":reset})];
    let sample = Sample::observed(Some(account), Some(&ended), expired).unwrap();
    assert_eq!(
        sample.for_prompt(Some(account), Some("gemini-3.8-pro"), observed),
        None
    );
}

#[test]
fn codex_quota_error_uses_only_current_exhausted_windows_of_the_verified_profile() {
    use crate::domain::provider_error::task_complete_error;
    use crate::services::turn_summary_line::codex_terminal_notice;
    use chrono::TimeZone;

    let now = Utc.with_ymd_and_hms(2026, 12, 13, 0, 0, 0).unwrap();
    let own = serde_json::json!({"buckets": [
        {"name": "5h", "limit": 100, "used": 99.8, "reset": now.timestamp() + 14400},
        {"name": "1d", "limit": 100, "used": 100, "reset": now.timestamp() + 3600},
        {"name": "7d", "limit": 100, "used": 80, "reset": now.timestamp() + 604800}
    ]})
    .to_string();
    let other = serde_json::json!({"buckets": [
        {"name": "5h", "limit": 100, "used": 100, "reset": now.timestamp() + 7200}
    ]})
    .to_string();
    let mut cache = Cache::default();
    for (provider, profile, data) in [
        ("codex", "bound", &own),
        ("codex", "other", &other),
        ("codex", "default", &other),
        ("claude", "claude-only", &other),
    ] {
        cache.quotas.insert(
            (provider.into(), profile.into()),
            (now, buckets(data, now, provider == "claude").unwrap()),
        );
    }
    let (message, code, cause) = task_complete_error(&serde_json::json!({
        "type":"task_complete","error":{"message":"request failed","code":"usage_limit_exceeded"}
    }))
    .unwrap();
    let notice = |profile| {
        codex_terminal_notice([&message, &code], cause, Some(now), || {
            codex_cache_reset(&cache, profile, now, now)
        })
    };
    assert!(notice("bound").contains("2026-12-13 10:00:00 KST"));
    assert!(!notice("bound").contains("11:00:00 KST"));
    assert!(!notice("bound").contains("13:00:00 KST"));
    for profile in ["unknown", "default", "claude-only"] {
        let text = notice(profile);
        assert!(text.contains("계정 사용량 한도"));
        assert!(!text.contains("재설정 시각"));
    }
    let after_freshness = now + chrono::Duration::minutes(16);
    assert_eq!(
        codex_cache_reset(&cache, "bound", now, after_freshness),
        None
    );
    let explicit = "Try again at Dec 13th, 2026 10:29 AM";
    assert!(
        codex_terminal_notice([explicit, &code], cause, Some(now), || panic!(
            "explicit reset must win"
        ))
        .contains("2026-12-13 10:29:00 KST")
    );
}
