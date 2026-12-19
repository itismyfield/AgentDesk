use super::super::*;
use super::posted_for_tests;
use crate::services::provider_teardown::test_support::{FakeTmux, cleared_for};

const CHANNEL: u64 = 9_000_000_006_483;

fn launch(name: &str, cwd: &std::path::Path, session: &str) -> String {
    let (tx, _rx) = std::sync::mpsc::channel();
    let (clearance, endpoint) = (
        cleared_for(name, Some(CHANNEL)),
        "http://127.0.0.1:9".to_string(),
    );
    execute_streaming_local_tui_tmux(
        "hello",
        Some(session),
        cwd.to_str().unwrap(),
        tx,
        None,
        name,
        Some(&clearance),
        Some(CHANNEL),
        Default::default(),
        Default::default(),
        None,
        endpoint,
    )
    .expect_err("the launch never completes")
}

// A tmux launch whose requested session has no transcript tells the channel once, however often
// the turn is launched again; a session whose transcript is there tells nothing.
#[test]
fn a_tmux_resume_without_its_transcript_is_announced_once_and_one_with_it_never() {
    const NAME: &str = "adk-i6483-fresh-notice";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = FakeTmux::install(NAME);
    tmux.mark_missing();
    let (home, cwd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _home = set("CLAUDE_CONFIG_DIR", home.path());
    let lost = uuid::Uuid::new_v4().to_string();
    let errors = [
        launch(NAME, cwd.path(), &lost),
        launch(NAME, cwd.path(), &lost),
    ];
    assert_eq!(posted_for_tests(&lost), 1, "{errors:?}");

    let kept = uuid::Uuid::new_v4().to_string();
    let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        cwd.path(),
        &kept,
        None,
    )
    .unwrap();
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    // The kept launch ends where the lost one did, past the transcript check.
    assert_eq!(launch(NAME, cwd.path(), &kept), errors[0]);
    assert_eq!(posted_for_tests(&kept), 0);
    crate::services::tmux_common::cleanup_session_temp_files(NAME);
}

#[tokio::test]
async fn herdr_resume_notice_respects_the_supplied_pool_pg() {
    use super::{Lost, forget_for_tests};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn post(pool: &sqlx::PgPool, requested: &str, lost: Lost<'static>) {
        let pool = pool.clone();
        let requested = requested.to_owned();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            super::announce_herdr(&runtime, (&pool, CHANNEL), &requested, lost);
        })
        .await
        .unwrap();
    }

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let observer = db.connect_and_migrate().await;
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = connections.clone();
    let options = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        });
    let closed = options.clone().connect(&db.database_url).await.unwrap();
    let shared = options.connect(&db.database_url).await.unwrap();
    closed.close().await;
    let initial = connections.load(Ordering::SeqCst);
    let unavailable = uuid::Uuid::new_v4().to_string();
    post(&closed, &unavailable, Lost::Unresumable).await;
    let closed_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&observer)
        .await
        .unwrap();
    forget_for_tests(&unavailable);

    let mut expected = Vec::new();
    for (lost, explanation) in [
        (
            Lost::OtherAccount,
            "은 이 계정에서 이어받을 수 없어 새 세션으로 시작했습니다",
        ),
        (
            Lost::Missing(std::path::Path::new("absent")),
            " 기록을 찾지 못해 새 세션으로 시작했습니다",
        ),
        (Lost::Unresumable, "을 이어받지 못해 새 세션으로 전환합니다"),
    ] {
        let requested = uuid::Uuid::new_v4().to_string();
        let short = &requested[..8];
        let key = format!("claude_resume_lost:{requested}");
        post(&shared, &requested, lost).await;
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE session_key = $1")
                .bind(&key)
                .fetch_one(&observer)
                .await
                .unwrap();
        assert_eq!(stored, 1);
        post(&shared, &requested, Lost::Unresumable).await;
        assert_eq!(posted_for_tests(&requested), 1);
        forget_for_tests(&requested);
        post(&shared, &requested, Lost::Unresumable).await;
        assert_eq!(posted_for_tests(&requested), 2);
        forget_for_tests(&requested);
        expected.push((
            format!("channel:{CHANNEL}"),
            key,
            "lifecycle.session_resume_failed".to_owned(),
            format!("♻️ 이전 세션 {short}{explanation}. 이전 대화 맥락은 이어지지 않습니다."),
        ));
    }
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT target, session_key, reason_code, content FROM message_outbox ORDER BY id",
    )
    .fetch_all(&observer)
    .await
    .unwrap();
    let extra = connections.load(Ordering::SeqCst) - initial;
    shared.close().await;
    observer.close().await;
    db.drop().await;
    eprintln!(
        "Herdr rows closed={closed_rows} total={} extra_connections={extra}",
        rows.len()
    );
    assert_eq!((closed_rows, extra), (0, 0));
    assert_eq!(rows, expected);
}

#[test]
fn missing_resume_places_the_previous_id_in_the_first_launch_instructions_only_when_fresh() {
    use crate::services::provider::session_prompt;
    use std::os::unix::fs::PermissionsExt;

    const NAME: &str = "adk-i8452-fresh-launch";
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let tmux = FakeTmux::install(NAME);
    tmux.enable_fixture_launch();
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let cli = home.path().join("claude");
    std::fs::write(
        &cli,
        "#!/bin/bash\nif [ \"$1\" = --version ]; then echo '2.1.346 (Claude Code)'; exit 0; fi\nprintf '%s\\0' \"$@\" > launch-args\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _home = set("CLAUDE_CONFIG_DIR", home.path());
    let _cli = set("AGENTDESK_CLAUDE_PATH", &cli);
    let id = uuid::Uuid::new_v4().to_string();
    let transcript =
        crate::services::claude_tui::transcript_tail::claude_transcript_path(cwd.path(), &id, None)
            .unwrap();
    for resume in [false, true] {
        if resume {
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            std::fs::write(&transcript, "{}\n").unwrap();
        }
        tmux.mark_missing();
        let token = std::sync::Arc::new(CancelToken::new());
        session_prompt::arm(
            &token,
            None,
            &ProviderKind::Claude,
            CHANNEL,
            "launch",
            vec![],
        );
        session_prompt::arm_fallback(&token, |previous| {
            let previous = previous.unwrap();
            format!("[직전 세션 session_id={}]", previous.session_id)
        });
        let _scope = session_prompt::Scope::enter(&token);
        let (tx, _rx) = std::sync::mpsc::channel();
        let clearance = cleared_for(NAME, Some(CHANNEL));
        let result = execute_streaming_local_tui_tmux(
            "unchanged input",
            Some(&id),
            cwd.path().to_str().unwrap(),
            tx,
            Some(token),
            NAME,
            Some(&clearance),
            Some(CHANNEL),
            Default::default(),
            Default::default(),
            Some("instructions"),
            "http://127.0.0.1:9".into(),
        );
        let args = std::fs::read_to_string(cwd.path().join("launch-args"))
            .unwrap_or_else(|error| panic!("{error}; {result:?}"));
        let args: Vec<_> = args.split('\0').collect();
        assert_eq!(args.contains(&"--resume"), resume);
        let instructions = args
            .windows(2)
            .find(|pair| pair[0] == "--append-system-prompt")
            .unwrap()[1];
        assert!(instructions.starts_with("instructions"));
        assert_eq!(instructions.contains(&id), !resume);
        assert!(!instructions.contains("path="));
    }
    crate::services::tmux_common::cleanup_session_temp_files(NAME);
}
