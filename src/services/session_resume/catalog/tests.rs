pub(crate) use super::test_support::Fixture;
use super::*;
use crate::services::session_selector_validity::Probe;
use filetime::{FileTime, set_file_mtime};
use std::io::Write;
use std::sync::Mutex;
use std::time::Duration;

fn logged<T>(body: impl FnOnce() -> T) -> (T, String) {
    #[derive(Clone, Default)]
    struct Logs(std::sync::Arc<Mutex<Vec<u8>>>);
    impl Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let value = tracing::subscriber::with_default(subscriber, body);
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    (value, text)
}

pub(in crate::services::session_resume) const PRIOR: &str = "22222222-2222-2222-2222-222222222222";
const OTHER: &str = "33333333-3333-3333-3333-333333333333";

#[test]
fn choices_show_sibling_title_time_and_resolve_selected_cwd_without_recorded_cwd() {
    let f = Fixture::new();
    f.transcript(
        &f.sibling,
        PRIOR,
        "{\"type\":\"ai-title\",\"aiTitle\":\"이전 작업\"}\n",
        2000,
    );
    let choices = f.choices(None, &HashSet::new(), "이전");
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].session_id, PRIOR);
    assert!(choices[0].label.contains("이전 작업 · "));
    assert!(
        choices[0]
            .label
            .contains("일 전 · claude-adk-cc-20260101-000002")
    );
}

#[test]
fn older_than_seven_days_is_excluded_before_lookup_or_copy_but_six_days_is_usable() {
    let f = Fixture::new();
    let now = SystemTime::now();
    let age =
        |days: u64| FileTime::from_system_time(now - Duration::from_secs(days * 24 * 60 * 60));
    let old = f.transcript(&f.current, PRIOR, "{}", 1000);
    let recent = f.transcript(&f.current, OTHER, "{}", 2000);
    set_file_mtime(&old, age(8)).unwrap();
    set_file_mtime(&recent, age(6)).unwrap();
    let other_home = f.root.path().join("other-home");
    f.transcript_in(&other_home, &f.sibling, PRIOR, "{}", 3000);
    let current = f.current.to_str().unwrap();
    let listed = choices(
        current,
        None,
        &HashSet::new(),
        Some(&f.home),
        std::slice::from_ref(&other_home),
        "",
        Instant::now() + Duration::from_secs(2),
    );
    assert_eq!(
        listed
            .iter()
            .map(|item| item.session_id.as_str())
            .collect::<Vec<_>>(),
        [OTHER]
    );
}

#[tokio::test]
async fn codex_direct_resume_rechecks_the_transcript_at_the_seven_day_boundary() {
    let f = Fixture::new();
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _runtime = crate::config::test_env::pin_runtime_host_with_lock(lock);
    let home = f.root.path().canonicalize().unwrap();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    let backup = home.join(".adk/profiles/codex/backup");
    let root = backup.join("sessions");
    let org = crate::services::discord::runtime_store::org_schema_path().unwrap();
    fs::create_dir_all(org.parent().unwrap()).unwrap();
    fs::write(
        org,
        serde_yaml::to_string(&serde_json::json!({
            "version": 1, "agents": {},
            "provider_auth_profiles": {"backup": {"provider": "codex", "home": backup}},
            "provider_auth_fallbacks": {"codex": {"fallback_profile": "backup"}}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("rollout-2026-12-06T00-00-00-{PRIOR}.jsonl"));
    fs::write(
        &path,
        [
            serde_json::json!({
                "type": "session_meta", "payload": {"id": PRIOR, "cwd": f.current}
            }),
            serde_json::json!({
                "type": "response_item", "payload": {"type": "message", "role": "developer",
                    "content": [{"type": "input_text", "text": "규칙 ".repeat(20_000)}]}
            }),
            serde_json::json!({
                "type": "response_item", "payload": {"type": "message", "role": "user",
                    "content": [{"type": "input_text",
                        "text": "<environment_context>\n  <cwd>/tmp</cwd>\n</environment_context>"}]}
            }),
            serde_json::json!({
                "type": "response_item", "payload": {"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "[User: 예시 (ID: 42)] 빌드가 왜 느려?"}]}
            }),
        ]
        .map(|record| format!("{record}\n"))
        .concat(),
    )
    .unwrap();
    let observed = SystemTime::UNIX_EPOCH
        + Duration::from_secs(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        );
    let seven_days = Duration::from_secs(7 * 86400);
    let backdate = |age| {
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(observed - age)
            .unwrap();
    };
    let check = || validate_codex_target(PRIOR, f.current.to_str().unwrap(), Some(&root), observed);
    backdate(seven_days);
    assert!(check().is_ok());
    backdate(seven_days + Duration::from_secs(1));
    assert_eq!(check(), Err(CodexTargetFailure::Expired));
    backdate(Duration::from_secs(6 * 86400));
    assert!(check().is_ok());
    let offered = |partial: &str| {
        provider_choices(
            crate::services::provider::ProviderKind::Codex,
            42,
            f.current.display().to_string(),
            None,
            HashSet::new(),
            partial.into(),
            Instant::now() + Duration::from_secs(2),
        )
    };
    assert!(
        offered(PRIOR)
            .await
            .iter()
            .any(|item| item.session_id == PRIOR),
        "resumable Codex rollout missing from autocomplete"
    );
    let labels: Vec<_> = offered("")
        .await
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert_eq!(
        labels,
        ["빌드가 왜 느려? · 6일 전 · claude-adk-cc-20260101-000001"]
    );
    assert_eq!(offered("느려").await.len(), 1);
    backdate(Duration::from_secs(8 * 86400));
    assert!(offered("").await.is_empty());
    fs::remove_file(&path).unwrap();
    assert_eq!(check(), Err(CodexTargetFailure::TranscriptMissing));
}

#[test]
fn transcript_age_probe_uses_new_threshold_after_config_reload() {
    use crate::services::provider::ProviderKind;
    crate::config::snapshot_reader_support::isolated(|| {
        let f = Fixture::new();
        let home = f.root.path().join("codex");
        let sessions = home.join("sessions/2026/12/06");
        fs::create_dir_all(&sessions).unwrap();
        let codex = sessions.join(format!("rollout-2026-12-06T00-00-00-{PRIOR}.jsonl"));
        let claude = f.transcript(&f.current, PRIOR, "{}\n", 1000);
        fs::write(
            &codex,
            format!(
                "{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":PRIOR,"cwd":f.current}})
            ),
        )
        .unwrap();
        let now = SystemTime::UNIX_EPOCH
            + Duration::from_secs(
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            );
        let path = f.root.path().join("idle.yaml");
        for (provider, home, transcript) in [
            (ProviderKind::Claude, &f.home, &claude),
            (ProviderKind::Codex, &home, &codex),
        ] {
            fs::write(&path, "server: {}\n").unwrap();
            assert!(matches!(
                crate::config_live_reload::reload_from_path(&path),
                crate::config_live_reload::ReloadOutcome::Applied { .. }
            ));
            let probe = Probe::in_home(
                provider.as_str(),
                f.current.clone(),
                PRIOR.into(),
                Some(home.clone()),
                crate::services::codex_tui::session::prove_codex_rollout_by_session_id,
            )
            .unwrap();
            set_file_mtime(
                transcript,
                FileTime::from_system_time(now - Duration::from_secs(3601)),
            )
            .unwrap();
            assert!(probe.expired(now).is_none());
            fs::write(&path, "server: {}\nsession_idle: {auto_clear_hours: 1}\n").unwrap();
            assert_eq!(
                crate::config_live_reload::reload_from_path(&path),
                crate::config_live_reload::ReloadOutcome::Applied {
                    restart_required: Vec::new()
                }
            );
            assert_eq!(probe.expired(now).unwrap().path(), transcript.as_path());
            set_file_mtime(
                transcript,
                FileTime::from_system_time(now - Duration::from_secs(3600)),
            )
            .unwrap();
            assert!(probe.expired(now).is_none());
        }
    });
}

#[test]
fn fresh_exact_boundary_old_and_absent_sources_are_the_same_age_rule_before_host_launch() {
    use crate::services::{provider::ProviderKind, session_selector_validity::AgeEvidence};
    let f = Fixture::new();
    let home = f.root.path().join("codex");
    let sessions = home.join("sessions/2026/12/06");
    fs::create_dir_all(&sessions).unwrap();
    let codex = sessions.join(format!("rollout-2026-12-06T00-00-00-{PRIOR}.jsonl"));
    let claude = f.transcript(&f.current, PRIOR, "{}\n", 1000);
    let codex_body = format!(
        "{}\n",
        serde_json::json!({"type":"session_meta","payload":{"id":PRIOR,"cwd":f.current}}),
    );
    fs::write(&codex, codex_body).unwrap();
    let now = SystemTime::UNIX_EPOCH
        + Duration::from_secs(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        );
    for (provider, home, path) in [
        (ProviderKind::Claude, &f.home, &claude),
        (ProviderKind::Codex, &home, &codex),
    ] {
        let probe = Probe::in_home(
            provider.as_str(),
            f.current.clone(),
            PRIOR.into(),
            Some(home.clone()),
            crate::services::codex_tui::session::prove_codex_rollout_by_session_id,
        )
        .unwrap();
        let age = |days: u64| FileTime::from_system_time(now - Duration::from_secs(days * 86_400));
        let stamp = |days| set_file_mtime(path, age(days)).unwrap();
        let other_cwd = Probe::in_home(
            provider.as_str(),
            f.sibling.clone(),
            PRIOR.into(),
            Some(home.clone()),
            crate::services::codex_tui::session::prove_codex_rollout_by_session_id,
        )
        .unwrap();
        let fallback = other_cwd.clone().with_fallback_cwd(f.current.clone());
        stamp(2);
        assert!(other_cwd.expired(now).is_none());
        assert_eq!(fallback.age_evidence(now), AgeEvidence::NotOldOrUnknown);
        for days in [1, 2] {
            stamp(days);
            assert!(probe.expired(now).is_none());
            assert!(fallback.expired(now).is_none());
        }
        for days in [3, 30] {
            stamp(days);
            let captured = probe.expired(now).expect("old exact provider transcript");
            assert_eq!(fallback.expired(now).as_ref(), Some(&captured));
            #[cfg(unix)]
            {
                use crate::services::tui_o::shadow::{SourceId, capture::file_identity};
                let (dev, ino) = file_identity(&fs::metadata(path).unwrap());
                let mut source = SourceId {
                    path: path.clone(),
                    session_id: PRIOR.into(),
                    dev,
                    ino,
                };
                assert!(probe.names_source(&source, &captured));
                source.ino = ino ^ 1;
                assert!(!probe.names_source(&source, &captured));
                source.ino = ino;
                source.session_id = "different-session".into();
                assert!(!probe.names_source(&source, &captured));
            }
            assert!(probe.still_expired(&captured));
            assert_eq!(captured.path(), path.as_path());
            stamp(1);
            assert!(
                !probe.still_expired(&captured),
                "a newer writer revoked the old age proof"
            );
        }
        stamp(8);
        match provider {
            ProviderKind::Claude => {
                let current_first = probe.clone().with_fallback_cwd(f.sibling.clone());
                let old = current_first.expired(now).unwrap();
                let alias = f.sibling.join("..").join(f.current.file_name().unwrap());
                assert_eq!(
                    probe.clone().with_fallback_cwd(alias).expired(now).as_ref(),
                    Some(&old)
                );
                let sibling = f.transcript(&f.sibling, PRIOR, "{}\n", 1000);
                set_file_mtime(&sibling, age(1)).unwrap();
                assert_eq!(fallback.age_evidence(now), AgeEvidence::NotOldOrUnknown);
                let with_fresh = current_first.age_evidence(now);
                let still_expired = current_first.still_expired(&old);
                set_file_mtime(&sibling, age(8)).unwrap();
                let both_old = current_first.age_evidence(now);
                fs::remove_file(&sibling).unwrap();
                fs::create_dir(&sibling).unwrap();
                assert_eq!(
                    (
                        with_fresh,
                        still_expired,
                        both_old,
                        current_first.age_evidence(now)
                    ),
                    (
                        AgeEvidence::NotOldOrUnknown,
                        false,
                        AgeEvidence::NotOldOrUnknown,
                        AgeEvidence::NotOldOrUnknown
                    )
                );
                fs::remove_dir(sibling).unwrap();
            }
            ProviderKind::Codex => {
                let archive = home.join("archived_sessions");
                fs::create_dir_all(&archive).unwrap();
                let duplicate = archive.join(path.file_name().unwrap());
                fs::copy(path, &duplicate).unwrap();
                assert_eq!(fallback.age_evidence(now), AgeEvidence::NotOldOrUnknown);
                fs::remove_file(duplicate).unwrap();
            }
            _ => unreachable!(),
        }
        fs::remove_file(path).unwrap();
        assert!(probe.expired(now).is_none());
        assert_eq!(fallback.age_evidence(now), AgeEvidence::Missing);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("unknown-transcript", path).unwrap();
            assert!(
                probe.age_evidence(now) == AgeEvidence::NotOldOrUnknown,
                "symlink is unknown, not expired"
            );
        }
    }
}

#[test]
fn choices_exclude_current_live_bound_and_other_agent_and_sdk() {
    let f = Fixture::new();
    let other_agent = f.root.path().join("claude-adk-dash-cc-20260101-000001");
    fs::create_dir_all(&other_agent).unwrap();
    f.transcript(&f.current, PRIOR, "{}\n", 1000);
    f.transcript(&f.sibling, OTHER, "{}\n", 2000);
    f.transcript(
        &other_agent,
        "44444444-4444-4444-4444-444444444444",
        "{}\n",
        3000,
    );
    f.transcript(
        &f.current,
        "55555555-5555-5555-5555-555555555555",
        "{\"entrypoint\":\"sdk-cli\"}\n",
        4000,
    );
    assert!(
        f.choices(Some(PRIOR), &HashSet::from([OTHER.to_string()]), "")
            .is_empty()
    );
}

#[test]
fn short_discovery_deadline_preserves_partial_results() {
    let f = Fixture::new();
    for n in 1..31 {
        f.transcript(
            &f.current,
            &uuid::Uuid::from_u128(n).to_string(),
            "{}\n",
            n as i64,
        );
    }
    let _delay = delay_previews_for_tests(f.home.clone(), Duration::from_millis(30));
    let start = Instant::now();
    let result = choices(
        f.current.to_str().unwrap(),
        None,
        &HashSet::new(),
        Some(&f.home),
        &[],
        "",
        start + Duration::from_millis(120),
    );
    assert!(
        !result.is_empty() && result.len() < 25,
        "partial result count={}",
        result.len()
    );
    assert!(start.elapsed() < Duration::from_millis(500));
}

#[test]
fn transcript_only_in_another_home_is_listed_then_copied_once_into_the_same_cwd_key() {
    let f = Fixture::new();
    let other = f.root.path().join("1-acct");
    let title = "{\"type\":\"ai-title\",\"aiTitle\":\"스왑 작업\"}\n";
    f.transcript_in(&other, &f.sibling, PRIOR, title, 2000);
    let current = f.current.to_str().unwrap();
    let homes = [other.clone()];
    let listed = choices(
        current,
        None,
        &HashSet::new(),
        Some(&f.home),
        &homes,
        "스왑",
        Instant::now() + Duration::from_secs(2),
    );
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0]
            .label
            .ends_with("claude-adk-cc-20260101-000002 · home 1-acct")
    );
}

#[test]
fn an_id_the_active_home_holds_is_listed_and_resumed_from_the_active_home_only() {
    let f = Fixture::new();
    let other = f.root.path().join("1-acct");
    let title = |name: &str| format!("{{\"type\":\"ai-title\",\"aiTitle\":\"{name}\"}}\n");
    f.transcript(&f.current, PRIOR, &title("활성"), 1000);
    f.transcript_in(&other, &f.sibling, PRIOR, &title("다른 home"), 2000);
    let homes = [other.clone()];
    let current = f.current.to_str().unwrap();
    let listed = choices(
        current,
        None,
        &HashSet::new(),
        Some(&f.home),
        &homes,
        "",
        Instant::now() + Duration::from_secs(2),
    );
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0].label.starts_with("활성 · "),
        "{}",
        listed[0].label
    );
    assert!(!listed[0].label.contains(" · home "), "{}", listed[0].label);
    let offered = |launch| offered_homes(homes.to_vec(), Some(&f.home), launch);
    assert_eq!(offered(Ok(None)), homes);
    assert_eq!(offered(Ok(Some(&f.home))), homes);
    assert!(offered(Ok(Some(&other))).is_empty());
    assert!(offered(Err("claude auth fallback picks the launch account")).is_empty());
}

#[test]
fn unusable_transcript_homes_warn_once_each_at_load_and_leave_the_list_alone() {
    let f = Fixture::new();
    let other = f.root.path().join("1-acct");
    let title = "{\"type\":\"ai-title\",\"aiTitle\":\"선언 home\"}\n";
    f.transcript_in(&other, &f.sibling, PRIOR, title, 1000);
    let config = f.root.path().join("agentdesk.yaml");
    let missing = f.root.path().join(r"no-such-home\quoted");
    let homes = serde_json::to_string(&[
        std::path::Path::new(".claude-b"),
        missing.as_path(),
        other.as_path(),
    ])
    .unwrap();
    let yaml = format!("server: {{}}\nproviders:\n  claude:\n    transcript_homes: {homes}\n");
    fs::write(&config, yaml).unwrap();
    let (loaded, logs) = logged(|| crate::config::load_from_path(&config).unwrap());
    let warned = |entry: &str| {
        let quoted = format!("{entry:?}");
        logs.lines()
            .filter(|line| line.contains("WARN") && line.contains("transcript_homes"))
            .filter(|line| line.contains(&quoted))
            .count()
    };
    assert_eq!(warned(".claude-b"), 1, "{logs}");
    assert_eq!(warned(missing.to_str().unwrap()), 1, "{logs}");
    assert_eq!(warned(other.to_str().unwrap()), 0, "{logs}");
    let listed = choices(
        f.current.to_str().unwrap(),
        None,
        &HashSet::new(),
        Some(&f.home),
        &declared_homes(&loaded),
        "",
        Instant::now() + Duration::from_secs(2),
    );
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0].label.ends_with(" · home 1-acct"),
        "{}",
        listed[0].label
    );
}
