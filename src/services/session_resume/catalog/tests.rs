pub(crate) use super::test_support::Fixture;
use super::*;
use filetime::{FileTime, set_file_mtime};
use std::io::{Cursor, Write};
use std::sync::Mutex;

/// Run `body` with this thread's log events captured as plain text.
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
    let resolved = resolve_cwd(
        Some(f.current.to_str().unwrap()),
        None,
        &choices[0].session_id,
        Some(&f.home),
        &[],
        Ok(None),
    )
    .unwrap();
    assert_eq!(resolved, f.sibling.to_string_lossy());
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
    let newer_copy = f.transcript_in(&other_home, &f.sibling, PRIOR, "{}", 3000);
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
    let discover = |live_bound| {
        discover_previous_claude_session_scoped(Some(current), None, &live_bound, Some(&f.home))
    };
    assert_eq!(discover(HashSet::new()).unwrap().session_id, OTHER);
    assert!(discover(HashSet::from([OTHER.to_string()])).is_none());
    let resolve = |id, homes: &[PathBuf]| {
        resolve_cwd(Some(current), None, id, Some(&f.home), homes, Ok(None))
    };
    let (_, axum::Json(error)) = resolve(PRIOR, std::slice::from_ref(&other_home))
        .unwrap_err()
        .into_response();
    assert!(error["error"].as_str().unwrap().contains("만료"));
    assert_eq!(resolve(OTHER, &[]).unwrap(), current);

    let stale_home = f.root.path().join("stale-home");
    let elsewhere = f.transcript_in(&other_home, &f.current, PRIOR, "{}", 4000);
    set_file_mtime(&elsewhere, age(8)).unwrap();
    set_file_mtime(&newer_copy, age(8)).unwrap();
    let (_, axum::Json(error)) = resolve_cwd(
        Some(current),
        None,
        PRIOR,
        Some(&stale_home),
        &[other_home],
        Ok(None),
    )
    .unwrap_err()
    .into_response();
    assert!(error["error"].as_str().unwrap().contains("만료"));
    assert!(!stale_home.exists());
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
            "provider_auth_fallbacks": {"codex": {"enabled": true}}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("rollout-2026-12-06T00-00-00-{PRIOR}.jsonl"));
    fs::write(
        &path,
        format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta", "payload": {"id": PRIOR, "cwd": f.current}
            })
        ),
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
    assert!(matches!(check(), Err(CodexTargetFailure::Expired)));
    backdate(Duration::from_secs(6 * 86400));
    assert!(check().is_ok());
    let resume = || {
        validate_codex_target_off_runtime(
            PRIOR.into(),
            f.current.display().to_string(),
            Some(42),
            "fixture".into(),
        )
    };
    assert!(resume().await.is_ok());
    let offered = || {
        provider_choices(
            crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
            42,
            f.current.display().to_string(),
            None,
            HashSet::new(),
            PRIOR.into(),
            Instant::now() + Duration::from_secs(2),
        )
    };
    assert!(
        offered().await.iter().any(|item| item.session_id == PRIOR),
        "resumable Codex rollout missing from autocomplete"
    );
    backdate(Duration::from_secs(8 * 86400));
    assert!(offered().await.is_empty());
    assert!(
        matches!(resume().await, Err(CodexTargetError::TranscriptMissing(reason)) if reason.contains("만료"))
    );
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        check(), Err(CodexTargetFailure::Other(CodexTargetError::TranscriptMissing(reason))) if !reason.contains("만료")
    ));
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
        for days in [6, 7] {
            stamp(days);
            assert!(probe.expired(now).is_none());
            assert!(fallback.expired(now).is_none());
        }
        for days in [8, 30] {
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
            stamp(6);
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
                set_file_mtime(&sibling, age(2)).unwrap();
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
    let source = f.transcript_in(&other, &f.sibling, PRIOR, title, 2000);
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
    // Without declared homes only the active home is searched.
    assert!(resolve_cwd(Some(current), None, PRIOR, Some(&f.home), &[], Ok(None)).is_err());
    assert_eq!(
        resolve_cwd(Some(current), None, PRIOR, Some(&f.home), &homes, Ok(None)).unwrap(),
        f.sibling.to_string_lossy()
    );
    let copy = claude_transcript_path(&f.sibling, PRIOR, Some(&f.home)).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), title);
    assert_eq!(fs::read_to_string(&source).unwrap(), title);
    assert!(
        !claude_transcript_path(&f.current, PRIOR, Some(&f.home))
            .unwrap()
            .exists()
    );
    // Once the active home holds a copy, a changed source is never copied again; a newer one refuses.
    fs::write(&source, "{}\n").unwrap();
    let error = resolve_cwd(
        Some(current),
        Some(f.sibling.to_str().unwrap()),
        PRIOR,
        Some(&f.home),
        &homes,
        Ok(None),
    )
    .unwrap_err();
    assert!(format!("{error:?}").contains("bytes"), "{error:?}");
    assert_eq!(fs::read_to_string(&copy).unwrap(), title);
}

#[test]
fn transcript_in_two_other_homes_is_refused_without_choosing_one() {
    let f = Fixture::new();
    let homes = [f.root.path().join("1-acct"), f.root.path().join("2-acct")];
    f.transcript_in(&homes[0], &f.current, PRIOR, "{}\n", 1000);
    f.transcript_in(&homes[1], &f.sibling, PRIOR, "{}\n", 2000);
    let error = resolve_cwd(
        Some(f.current.to_str().unwrap()),
        None,
        PRIOR,
        Some(&f.home),
        &homes,
        Ok(None),
    )
    .unwrap_err();
    let (status, axum::Json(body)) = error.into_response();
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("Claude config home 2곳")
    );
    assert!(!f.home.exists());
}

#[test]
fn failed_copy_refuses_and_leaves_no_partial_transcript_in_the_active_home() {
    let f = Fixture::new();
    let other = f.root.path().join("1-acct");
    f.transcript_in(&other, &f.current, PRIOR, "{}\n", 1000);
    // A directory occupying the target name makes the final publish fail at the resume boundary.
    let target = claude_transcript_path(&f.current, PRIOR, Some(&f.home)).unwrap();
    fs::create_dir_all(&target).unwrap();
    let current = f.current.to_str().unwrap();
    let error = resolve_cwd(
        Some(current),
        None,
        PRIOR,
        Some(&f.home),
        std::slice::from_ref(&other),
        Ok(None),
    )
    .unwrap_err();
    let (status, axum::Json(body)) = error.into_response();
    assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("복사하지 못함"));
    let entries = |dir: &Path| fs::read_dir(dir).map_or(0, |dir| dir.count());
    assert_eq!(entries(target.parent().unwrap()), 1);
    // A read that fails mid-copy leaves neither the target nor a temp file behind.
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk gone"))
        }
    }
    let fresh = f
        .home
        .join("projects")
        .join("fresh")
        .join(format!("{PRIOR}.jsonl"));
    let input = Cursor::new(b"{\"type\":\"user\"}\n".to_vec()).chain(Broken);
    assert!(copy_without_partial(input, SystemTime::UNIX_EPOCH, &fresh).is_err());
    assert_eq!(entries(fresh.parent().unwrap()), 0);
}

#[test]
fn copy_is_refused_before_writing_when_the_launch_home_differs_or_a_candidate_is_unreadable() {
    let f = Fixture::new();
    let other = f.root.path().join("1-acct");
    let source = f.transcript_in(&other, &f.sibling, PRIOR, "{}\n", 1000);
    let profile = f.root.path().join("profile");
    // A home path the OS cannot stat stands in for an unreadable candidate.
    let both = [other.clone(), f.root.path().join("bad\0home")];
    let mismatch = format!(
        "복사 대상 {}와 다음 실행 Claude home {}",
        f.home.display(),
        profile.display()
    );
    type Case<'a> = (&'a [PathBuf], Result<Option<&'a Path>, &'a str>, &'a str);
    let cases: [Case; 3] = [
        (std::slice::from_ref(&other), Ok(Some(&profile)), &mismatch),
        (
            std::slice::from_ref(&other),
            Err("claude auth fallback chooses the account at launch"),
            "다음 실행 Claude home을 확정하지 못함",
        ),
        (&both, Ok(None), "확인하지 못해 복사하지 않음"),
    ];
    for (homes, launch, expected) in cases {
        let current = f.current.to_str().unwrap();
        let error = resolve_cwd(Some(current), None, PRIOR, Some(&f.home), homes, launch);
        let (status, axum::Json(body)) = error.unwrap_err().into_response();
        assert_eq!(status, axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body["error"].as_str().unwrap().contains(expected), "{body}");
        assert!(
            !f.home.exists(),
            "{expected}: nothing is written to the active home"
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), "{}\n");
    }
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
    let resolved = resolve_cwd(Some(current), None, PRIOR, Some(&f.home), &homes, Ok(None));
    assert_eq!(resolved.unwrap(), current);
    // A declared home is offered only while the copy would land in the home the next launch reads.
    let offered = |launch| offered_homes(homes.to_vec(), Some(&f.home), launch);
    assert_eq!(offered(Ok(None)), homes);
    assert_eq!(offered(Ok(Some(&f.home))), homes);
    assert!(offered(Ok(Some(&other))).is_empty());
    assert!(offered(Err("claude auth fallback picks the launch account")).is_empty());
    assert!(
        !claude_transcript_path(&f.sibling, PRIOR, Some(&f.home))
            .unwrap()
            .exists()
    );
}

#[test]
fn subagent_files_are_copied_with_the_transcript_or_not_at_all() {
    let f = Fixture::new();
    let other = f.root.path().join("1-acct");
    let source = f.transcript_in(&other, &f.current, PRIOR, "{}\n", 1000);
    let subagents = |transcript: &Path| transcript.with_extension("").join("subagents");
    fs::create_dir_all(subagents(&source)).unwrap();
    let files = [
        ("agent-a.jsonl", "{\"type\":\"user\"}\n"),
        ("agent-a.meta.json", "{}"),
    ];
    for (name, body) in files {
        fs::write(subagents(&source).join(name), body).unwrap();
    }
    let snapshot = |root: &Path| {
        let mut all = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                match entry.file_type().unwrap().is_dir() {
                    true => stack.push(entry.path()),
                    false => all.push((entry.path(), fs::read(entry.path()).unwrap())),
                }
            }
        }
        all.sort();
        all
    };
    let before = snapshot(&other);
    let current = f.current.to_str().unwrap();
    let homes = [other.clone()];
    let resume = || resolve_cwd(Some(current), None, PRIOR, Some(&f.home), &homes, Ok(None));
    // A non-file entry or a failed transcript publish refuses and leaves no partial copy.
    let nested = subagents(&source).join("nested");
    fs::create_dir(&nested).unwrap();
    assert!(resume().is_err());
    assert_eq!(snapshot(&f.home), Vec::new());
    fs::remove_dir(&nested).unwrap();
    let target = claude_transcript_path(&f.current, PRIOR, Some(&f.home)).unwrap();
    fs::create_dir_all(&target).unwrap();
    assert!(resume().is_err());
    assert!(!target.with_extension("").exists());
    fs::remove_dir(&target).unwrap();
    assert_eq!(resume().unwrap(), current);
    for (name, body) in files {
        assert_eq!(
            fs::read_to_string(subagents(&target).join(name)).unwrap(),
            body
        );
    }
    assert_eq!(snapshot(&other), before);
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

#[test]
fn subagent_files_that_cannot_be_withdrawn_are_named_in_one_warning() {
    let f = Fixture::new();
    let published = f.root.path().join("project").join(PRIOR);
    fs::create_dir_all(published.join("subagents")).unwrap();
    fs::write(published.join("subagents").join("agent-a.jsonl"), "{}\n").unwrap();
    // A non-empty temp owner refuses the move back, as any failed withdrawal would.
    let stage = tempfile::TempDir::new_in(f.root.path()).unwrap();
    fs::write(stage.path().join("occupied"), "").unwrap();
    let ((), logs) = logged(|| withdraw(&published, stage));
    let warnings: Vec<_> = logs.lines().filter(|line| line.contains("WARN")).collect();
    assert_eq!(warnings.len(), 1, "{logs}");
    assert!(warnings[0].contains(published.to_str().unwrap()), "{logs}");
    assert!(published.join("subagents").join("agent-a.jsonl").is_file());
}
