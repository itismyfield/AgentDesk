//! The public health body built from a real snapshot drives the deploy readiness shell predicate.

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use serde_json::{Value, json};

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::health::{
    HealthRegistry, build_public_health_snapshot, role_expected,
};
use crate::services::tui_o::alarm::{self, AlarmRouter};
use crate::services::tui_o::cutover::test_override;
use crate::services::tui_o::writer::WriterAlarm;

const WRITER_CHANNEL: u64 = 61_325_001;
const CHANNELS: &[(u64, RuntimeHandoffKind)] = &[(WRITER_CHANNEL, RuntimeHandoffKind::ClaudeTui)];

async fn public_body(standby: bool, channels: Option<&[(u64, RuntimeHandoffKind)]>) -> Value {
    let registry = HealthRegistry::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    if standby {
        registry.register_standby("claude".into(), shared).await;
    } else {
        registry.register_worker("claude".into(), shared).await;
    }
    let _o = channels.map(test_override::force_channels);
    let mut json = serde_json::to_value(build_public_health_snapshot(&registry).await).unwrap();
    // The database, dashboard and standby axes `health_response` sets around the snapshot.
    for axis in ["db", "server_up", "dashboard"] {
        json[axis] = true.into();
    }
    let standby = registry.all_providers_are_standby().await;
    if standby {
        json["cluster_standby"] = true.into();
    }
    role_expected::attach(
        &mut json,
        standby,
        role_expected::configured_runner(),
        vec![],
    );
    super::super::tests::public_health_json(json)
}

/// Every executable on PATH except jq, so the predicate takes its jq-less path.
fn path_without_jq(farm: &Path) -> std::ffi::OsString {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap()) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let link = farm.join(entry.file_name());
            if entry.file_name() != "jq" && !link.exists() {
                let _ = std::os::unix::fs::symlink(entry.path(), link);
            }
        }
    }
    farm.as_os_str().to_owned()
}

/// Whether the deploy-release and deploy.sh readiness calls both accept the raw `body`; they must agree.
fn ready(body: &str, jq: bool) -> bool {
    let farm = tempfile::tempdir().unwrap();
    let mut command = Command::new("bash");
    if !jq {
        command.env("PATH", path_without_jq(farm.path()));
    }
    let script = r#"
        [ "$(command -v jq >/dev/null 2>&1 && echo 1 || echo 0)" = "$WANT_JQ" ] || exit 90
        . "$DEFAULTS" || exit 91
        release=0; health_json_is_ready "$BODY" 1 1 1 1 >/dev/null 2>&1 || release=1
        plain=0; health_json_is_ready "$BODY" 0 1 >/dev/null 2>&1 || plain=1
        [ "$release" = "$plain" ] || exit 92
        exit "$release""#;
    let status = command
        .args(["-c", script])
        .env("WANT_JQ", if jq { "1" } else { "0" })
        .env(
            "DEFAULTS",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/_defaults.sh"),
        )
        .env("BODY", body)
        .status()
        .unwrap();
    match status.code() {
        Some(0) => true,
        Some(1) => false,
        other => panic!("readiness harness failed ({other:?}, jq={jq}) for {body}"),
    }
}

fn assert_ready(label: &str, body: &str, expected: bool) {
    for jq in [true, false] {
        assert_eq!(ready(body, jq), expected, "{label} (jq={jq}): {body}");
    }
}

fn reasons(body: &Value) -> Vec<&str> {
    let reasons = body["degraded_reasons"].as_array().unwrap();
    reasons.iter().filter_map(Value::as_str).collect()
}

#[test]
fn peer_deploy_uses_its_own_health_policy_evidence() {
    let script = r#"
        set -euo pipefail
        . "$SCRIPTS/_defaults.sh"
        . "$SCRIPTS/lib/deploy_preexisting_degraded.sh"
        . "$SCRIPTS/lib/deploy_peer_verdict.sh"
        unset AGENTDESK_DEPLOY_ALLOW_DEGRADED
        DEPLOY_PEER_VERDICT_TIMEOUT_SECS=0
        DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS=1
        export DEPLOY_PREEXISTING_READER_CHANNEL_IDS=888 DEPLOY_E2E_SMOKE_CHANNEL_IDS=777

        _probe_peer_deploy_state() {
            printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
                success complete target-head read false degraded "$body" none "$readers" "$smoke"
        }

        failed=0
        while IFS=';' read -r name readers smoke alarms want; do
            printf -v body '{"ok":false,"status":"degraded","db":true,"server_up":true,"dashboard":true,"fully_recovered":true,"degraded_reasons":%s}' "$alarms"
            rc=0
            verdict=$(_wait_for_peer_deploy_verdict fixture-peer log manifest 1 target-head) || rc=$?
            if [ "$rc" != "$want" ]; then
                printf '%s: expected peer exit %s, got %s\n%s\n' "$name" "$want" "$rc" "$verdict" >&2
                failed=1
            fi
            if [[ "$name" == smoke-* ]]; then
                primary_rc=0
                DEPLOY_E2E_SMOKE_CHANNEL_IDS="${smoke#smoke:}" \
                    health_json_is_ready "$body" 1 1 1 1 >/dev/null || primary_rc=$?
                if [ "$rc" != "$primary_rc" ]; then
                    printf '%s: peer exit %s differs from primary exit %s with the same smoke list\n' \
                        "$name" "$rc" "$primary_rc" >&2
                    failed=1
                fi
            fi
        done <<'CASES'
old-reader;readers:222;smoke:;["tui_o:too_many_readers:222"];0
new-reader;readers:222;smoke:;["tui_o:too_many_readers:222","tui_o:too_many_readers:2220"];1
malformed-reader;readers:222|;smoke:;["tui_o:too_many_readers:222"];1
other-alarm;readers:222;smoke:;["tui_o:boundary_pending:222"];1
smoke-peer-only;readers:;smoke:333;["tui_o:too_many_readers:333","tui_o:boundary_pending:333"];0
smoke-primary-only;readers:;smoke:333;["tui_o:boundary_pending:777"];1
smoke-malformed;readers:;smoke:333|;["tui_o:boundary_pending:333"];1
CASES
        exit "$failed"
    "#;
    let output = Command::new("bash")
        .args(["-c", script])
        .env(
            "SCRIPTS",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "peer deploy verdict failed ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[tokio::test]
async fn public_health_proves_the_tui_gateway_reason_to_the_readiness_predicate() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::public_health_proves_the_tui_gateway_reason_to_the_readiness_predicate"
    )) {
        return;
    }
    let reason = "provider:claude:tui_output_requires_gateway";
    // An empty writer list carries no gateway reason.
    let empty = public_body(false, Some(&[])).await;
    assert!(
        empty.get("tui_output_gateway_channels").is_none(),
        "{empty}"
    );
    assert!(!reasons(&empty).contains(&reason), "{empty}");
    assert_ready("empty writer list", &empty.to_string(), true);

    let worker = public_body(false, Some(CHANNELS)).await;
    assert!(reasons(&worker).contains(&reason), "{worker}");
    assert_eq!(
        worker["tui_output_gateway_channels"],
        json!(["claude:worker:complete:1"])
    );
    assert_ready("verified worker", &worker.to_string(), true);
    // Served bytes need not be compact: whitespace between array tokens must not change the verdict.
    let pretty = serde_json::to_string_pretty(&worker).unwrap();
    assert_ready("verified worker, pretty-printed", &pretty, true);
    assert_ready(
        "verified standby",
        &public_body(true, Some(CHANNELS)).await.to_string(),
        true,
    );

    for evidence in [
        json!(["claude:gateway:complete:1"]),
        json!(["claude:worker:incomplete:1"]),
        json!(["claude:worker:complete:0"]),
        json!(["codex:worker:complete:1"]),
        json!(["claude::complete:1"]),
        json!(["claude:worker:complete:1", "claude:gateway:complete:1"]),
        Value::Null,
    ] {
        let mut body = worker.clone();
        body["tui_output_gateway_channels"] = evidence.clone();
        assert_ready(&format!("unverified {evidence}"), &body.to_string(), false);
    }

    let router = AlarmRouter::for_process(None, None);
    router.raise_at_for_test(
        WRITER_CHANNEL,
        &WriterAlarm::PausedNoGateway,
        Instant::now(),
    );
    assert_ready(
        "paused writer",
        &public_body(false, Some(CHANNELS)).await.to_string(),
        false,
    );
    alarm::gateway_resumed(WRITER_CHANNEL);
    assert_ready(
        "resumed writer",
        &public_body(false, Some(CHANNELS)).await.to_string(),
        true,
    );
    let blocked = WriterAlarm::Blocked { status: 403 };
    router.raise_at_for_test(WRITER_CHANNEL, &blocked, Instant::now());
    alarm::gateway_resumed(WRITER_CHANNEL);
    assert_ready(
        "blocked writer",
        &public_body(false, Some(CHANNELS)).await.to_string(),
        false,
    );
}

/// A configured runner's standby reads healthy and carries the marker that makes the readiness
/// predicate accept it; without the marker the same healthy standby stays contradictory.
#[tokio::test]
async fn configured_runner_standby_is_healthy_and_deploy_ready_by_its_marker() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::configured_runner_standby_is_healthy_and_deploy_ready_by_its_marker"
    )) {
        return;
    }
    let runner_role = role_expected::set_configured_runner_for_tests(true);
    let runner = public_body(true, Some(CHANNELS)).await;
    assert_eq!(runner["ok"], true, "{runner}");
    assert_eq!(runner["cluster_standby"], true, "{runner}");
    assert_eq!(runner["standby_expected"], true, "{runner}");
    assert!(reasons(&runner).is_empty(), "{runner}");
    assert_eq!(
        runner["role_expected_reasons"],
        json!([
            "provider:claude:gateway_standby",
            "provider:claude:tui_output_requires_gateway"
        ])
    );
    assert_ready("configured runner standby", &runner.to_string(), true);

    let mut unmarked = runner.clone();
    unmarked.as_object_mut().unwrap().remove("standby_expected");
    assert_ready(
        "healthy standby without the marker",
        &unmarked.to_string(),
        false,
    );

    drop(runner_role);
    let auto = public_body(true, Some(CHANNELS)).await;
    assert_eq!(auto["ok"], false, "{auto}");
    assert!(auto.get("standby_expected").is_none(), "{auto}");
    assert_ready("auto standby", &auto.to_string(), true);
}
