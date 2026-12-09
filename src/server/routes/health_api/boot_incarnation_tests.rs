//! The per-process boot incarnation on both `health_response` arms.

use std::sync::Arc;

use super::super::tests::health_body;
use crate::services::discord::health::HealthRegistry;

#[test]
fn detail_health_carries_one_boot_incarnation_per_process() {
    if super::super::db_deadline_tests::resource_regression_tests::rerun_alone(concat!(
        module_path!(),
        "::detail_health_carries_one_boot_incarnation_per_process"
    )) {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for registry in [Some(Arc::new(HealthRegistry::new())), None] {
                let first = health_body("/health/detail", registry.clone()).await;
                let again = health_body("/health/detail", registry.clone()).await;
                let incarnation = first["boot_incarnation"]
                    .as_str()
                    .unwrap_or_else(|| panic!("detail lacks boot_incarnation: {first}"));
                assert!(uuid::Uuid::parse_str(incarnation).is_ok(), "{incarnation}");
                assert_eq!(incarnation, super::boot_incarnation());
                assert_eq!(
                    incarnation,
                    crate::services::cluster::readiness::boot_id(),
                    "readiness and health must identify the same process"
                );
                assert_eq!(again["boot_incarnation"], first["boot_incarnation"]);

                let public = health_body("/health", registry.clone()).await;
                assert!(
                    public.get("boot_incarnation").is_none(),
                    "the public allowlist must not carry boot_incarnation: {public}"
                );
                assert!(public.get("legacy_body_census").is_none());
                assert_eq!(first["legacy_body_census"]["boot_id"], incarnation);
                assert_eq!(first["legacy_body_census"]["status"], "INCONCLUSIVE");
            }
        });
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn process_boot_logs_one_memory_sample_at_ten_minutes() {
    use std::sync::Mutex;
    use std::time::Duration;

    use crate::services::process_boot::{initialize, schedule_memory_sample};
    use crate::test_support::wait::{WAIT_CAP, poll_within};

    if super::super::db_deadline_tests::resource_regression_tests::rerun_alone(concat!(
        module_path!(),
        "::process_boot_logs_one_memory_sample_at_ten_minutes"
    )) {
        return;
    }

    let file = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(Mutex::new(file.reopen().unwrap()))
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let boot = initialize();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap();
    let read_log = || std::fs::read_to_string(file.path()).unwrap();
    runtime.block_on(async {
        tokio::time::advance(Duration::from_secs(60)).await;
        schedule_memory_sample();
        schedule_memory_sample();
        tokio::time::advance(Duration::from_secs(539)).await;
        tokio::task::yield_now().await;
        assert!(read_log().is_empty());

        tokio::time::advance(Duration::from_secs(2)).await;
        poll_within(
            async || {
                read_log()
                    .contains("process boot memory sample")
                    .then_some(())
                    .ok_or_else(|| "boot memory sample has not been logged".into())
            },
            WAIT_CAP,
            "process boot memory sample",
        )
        .await
        .unwrap();
        schedule_memory_sample();
        for _ in 0..2 {
            tokio::time::advance(Duration::from_secs(300)).await;
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(2400)).await;
        poll_within(
            async || {
                (read_log().matches("process periodic memory sample").count() == 2)
                    .then_some(())
                    .ok_or_else(|| "periodic memory samples have not been logged".into())
            },
            WAIT_CAP,
            "process periodic memory sample",
        )
        .await
        .unwrap();
    });
    drop(runtime);

    let log = read_log();
    let samples: Vec<_> = log
        .lines()
        .filter(|line| line.contains("process boot memory sample"))
        .collect();
    let [sample] = samples.as_slice() else {
        panic!("expected one process boot memory sample: {log}");
    };
    assert!(sample.contains(&format!("boot_id={}", boot.id)));
    let value = |sample: &str, name: &str| {
        sample
            .split_ascii_whitespace()
            .filter_map(|part| part.split_once('='))
            .find(|&(key, _)| key == name)
            .and_then(|(_, value)| value.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("missing {name} in {sample}"))
    };
    let field = |name: &str| value(sample, name);
    assert!((600..610).contains(&field("uptime_secs")));
    let periodic: Vec<_> = log
        .lines()
        .filter(|line| line.contains("process periodic memory sample"))
        .collect();
    let [quarter, hour] = periodic.as_slice() else {
        panic!("expected periodic samples at 15 and 60 minutes: {log}");
    };
    assert!((900..910).contains(&value(quarter, "uptime_secs")));
    assert!((3600..3610).contains(&value(hour, "uptime_secs")));
    for cache in [
        "read_stamp",
        "registry",
        "notice_batch",
        "native_sources",
        "snapshot",
    ] {
        for line in [*sample, *quarter, *hour] {
            value(line, &format!("{cache}_entries"));
            value(line, &format!("{cache}_bytes"));
        }
    }
    assert!(field("rss_bytes") > 0 && field("boot_peak_rss_bytes") > 0);
    #[cfg(target_os = "linux")]
    assert!(field("pss_bytes") > 0);
    #[cfg(target_os = "macos")]
    assert!(field("phys_footprint_bytes") > 0);
}

#[test]
fn m9_unwitnessed_health_omits_running_binary_on_both_paths() {
    if super::super::db_deadline_tests::resource_regression_tests::rerun_alone(concat!(
        module_path!(),
        "::m9_unwitnessed_health_omits_running_binary_on_both_paths"
    )) {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for registry in [Some(Arc::new(HealthRegistry::new())), None] {
                let detail = health_body("/health/detail", registry.clone()).await;
                let public = health_body("/health", registry).await;
                assert!(public.get("running_binary").is_none());
                assert!(detail.get("running_binary").is_none());
            }
        });
}

#[cfg(target_os = "linux")]
#[test]
fn m9_running_health_reports_a_verified_release_pair() {
    use std::{env, fs, process::Command};

    const CHILD: &str = "ADK_TEST_RELEASE_PAIR_CHILD";
    let source = "a".repeat(40);
    let target = "x86_64-unknown-linux-gnu";
    if env::var_os(CHILD).is_none() {
        let executable = env::current_exe().unwrap();
        let release = tempfile::tempdir_in(executable.parent().unwrap()).unwrap();
        let binary = release.path().join("agentdesk");
        fs::hard_link(&executable, &binary).unwrap();
        let image = crate::services::session_host::policy::file::image(&binary).unwrap();
        fs::write(
            release.path().join("agentdesk.source.json"),
            serde_json::json!({
                "schema_version": 1,
                "source_sha": source,
                "target": target,
                "sha256": hex::encode(image.digest()),
            })
            .to_string(),
        )
        .unwrap();
        let name = concat!(
            module_path!(),
            "::m9_running_health_reports_a_verified_release_pair"
        );
        let output = Command::new(binary)
            .args(["--exact", name.split_once("::").unwrap().1])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    crate::services::running_binary::initialize();
    let advertised =
        crate::services::cluster::intake_worker_capabilities::registration_capabilities(
            &serde_json::json!({}),
        );
    assert_eq!(advertised["running_build"]["source_sha"], source);
    let exe = env::current_exe().unwrap();
    let installation = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let installed = installation.path().join("agentdesk");
    crate::services::running_binary::copy_current_to(&exe, &installed).unwrap();
    let metadata = installed.with_file_name("agentdesk.source.json");
    assert_eq!(
        fs::read(&metadata)
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).unwrap())
            .unwrap(),
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(exe.with_file_name("agentdesk.source.json")).unwrap()
        )
        .unwrap()
    );
    // Publication is pinned at startup; the service never rereads the pathname.
    fs::remove_file(exe.with_file_name("agentdesk.source.json")).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for registry in [Some(Arc::new(HealthRegistry::new())), None] {
                let detail = health_body("/health/detail", registry.clone()).await;
                let public = health_body("/health", registry).await;
                let record = &detail["running_binary"];
                assert_eq!(record["source_sha"], source);
                assert_eq!(record["target"], target);
                assert!(record["observed_at"].is_string());
                assert_eq!(
                    record["boot_started_at_ms"],
                    crate::services::process_boot::initialize().started_at_ms
                );
                assert!(public.get("running_binary").is_none());
            }
        });
}
