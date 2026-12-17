//! The provenance rule against scripted pane readings and a fake OS.
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use super::test_support::{CHILD, FakeOs, NONCE, PROVIDER, SHELL, at, context, env_naming};
use super::*;

fn witness(pid: u32) -> ServerWitness {
    ServerWitness::for_test(pid)
}

fn listed(pids: &[u32]) -> PaneProcesses {
    from(1, pids)
}

fn from(server: u32, pids: &[u32]) -> PaneProcesses {
    let foreground = ForegroundProcesses::Listed(pids.to_vec());
    (Ok((Some(SHELL), foreground)), Ok(witness(server)))
}

/// Readings in order; the last one repeats. Counts every read.
struct Pane {
    readings: RefCell<VecDeque<PaneProcesses>>,
    reads: Cell<usize>,
}

impl Pane {
    fn new(readings: Vec<PaneProcesses>) -> Self {
        Self {
            readings: RefCell::new(readings.into()),
            reads: Cell::new(0),
        }
    }

    fn read(&self) -> PaneProcesses {
        self.reads.set(self.reads.get() + 1);
        let mut readings = self.readings.borrow_mut();
        if readings.len() > 1 {
            readings.pop_front().unwrap()
        } else {
            readings[0].clone()
        }
    }
}

const OTHER: &str = "fedcba9876543210fedcba9876543210";

fn run(pane: &Pane, os: &FakeOs, window: Duration) -> Result<ExpectedExecution, EvidenceGap> {
    let server = witness(1);
    let request = ProbeRequest {
        provider: "claude",
        nonce: NONCE,
        launched_at: UNIX_EPOCH + Duration::from_secs(1_000),
        witness: &server,
        window,
    };
    probe(&|| pane.read(), os, &request)
}

// The environment must name this execution's own context file, which must name it back.
#[test]
fn probe_refuses_a_context_of_another_nonce() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let own = context(NONCE);
    let other = context(OTHER);
    let cases = [
        other.clone(),
        own.with_file_name("elsewhere.json"),
        PathBuf::from("/tmp").join(own.file_name().unwrap()),
    ];
    for path in cases {
        let os = FakeOs::launched(env_naming(&path));
        let pane = Pane::new(vec![listed(&[PROVIDER])]);
        let result = run(&pane, &os, PROVIDER_WINDOW);
        assert!(
            matches!(result, Err(EvidenceGap::OtherNonce(_))),
            "{path:?}: {result:?}"
        );
    }
    // The own path whose file names another execution.
    std::fs::copy(&other, &own).unwrap();
    let os = FakeOs::launched(env_naming(&own));
    let result = run(&Pane::new(vec![listed(&[PROVIDER])]), &os, PROVIDER_WINDOW);
    assert!(
        matches!(result, Err(EvidenceGap::OtherNonce(_))),
        "{result:?}"
    );
}

#[test]
fn pane_checks_allow_identity_and_reject_other_herdr_variables() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let own = context(NONCE);
    let mut environ = env_naming(&own);
    #[cfg(not(unix))]
    environ.extend(["HERDR_ENV=1".into(), "HERDR_PANE_ID=w1:p1".into()]);
    #[cfg(unix)]
    {
        let script = crate::services::herdr_launch::unset_herdr_env_before_exec(
            "export HERDR_FUTURE_KEY=1\nexec /usr/bin/env",
        )
        .unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .env_clear()
            .env("HERDR_ENV", "1")
            .env("HERDR_PANE_ID", "w1:p1")
            .env("HERDR_PANE_RUNTIME_ID", "test")
            .output()
            .unwrap();
        assert!(output.status.success());
        let child = String::from_utf8(output.stdout).unwrap();
        environ.extend(child.lines().map(str::to_owned));
    }
    assert!(environ.iter().any(|entry| entry == "HERDR_ENV=1"));
    assert!(environ.iter().any(|entry| entry == "HERDR_PANE_ID=w1:p1"));
    let os = FakeOs::launched(environ.clone());
    let pane = Pane::new(vec![listed(&[PROVIDER])]);
    assert_eq!(
        run(&pane, &os, Duration::ZERO).map(|e| e.provider_process.pid),
        Ok(PROVIDER)
    );
    assert!(matches!(
        occupant(listed(&[PROVIDER]), &os, &witness(1)),
        PaneOccupant::Provider { context, .. } if context == own
    ));

    for key in [
        "HERDR_SOCKET_PATH",
        "HERDR_SESSION",
        "HERDR_BIN_PATH",
        "HERDR_CONFIG_PATH",
        "HERDR_TAB_ID",
        "HERDR_WORKSPACE_ID",
        "HERDR_PANE_ID_EXTRA",
        "HERDR_PANE_RUNTIME_ID",
    ] {
        let entry = format!("{key}=present");
        let os = FakeOs::launched([environ.clone(), vec![entry.clone()]].concat());
        assert_eq!(
            run(&pane, &os, Duration::ZERO),
            Err(EvidenceGap::HerdrEnvPresent(key.into()))
        );
        assert_eq!(
            occupant(listed(&[PROVIDER]), &os, &witness(1)),
            PaneOccupant::Unreadable(format!("{:?}", EvidenceGap::HerdrEnvPresent(entry)))
        );
    }
}

// Every reading must come from the server the launch was sent to.
#[test]
fn probe_refuses_readings_from_another_server() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let environ = env_naming(&context(NONCE));
    for at_reading in 0..3 {
        let mut readings = vec![listed(&[PROVIDER]); 3];
        readings[at_reading] = from(2, &[PROVIDER]);
        let pane = Pane::new(readings);
        let os = FakeOs::launched(environ.clone());
        assert_eq!(
            run(&pane, &os, PROVIDER_WINDOW),
            Err(EvidenceGap::ServerChanged),
            "reading {at_reading}"
        );
    }
    let pane = Pane::new(vec![(
        Ok((Some(SHELL), ForegroundProcesses::Listed(vec![PROVIDER]))),
        Err(RestoreUnverified::NoPeer),
    )]);
    let os = FakeOs::launched(environ);
    assert_eq!(
        run(&pane, &os, PROVIDER_WINDOW),
        Err(EvidenceGap::ServerChanged)
    );
}
