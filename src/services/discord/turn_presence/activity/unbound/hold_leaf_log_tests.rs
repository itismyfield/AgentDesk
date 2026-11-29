use super::super::{
    Absence, BTreeMap, Candidates, HostScope, HostedLookup, Inventory, ProviderKind, Scope,
    Verdict, decide_unbound, unbound_candidates,
};
use super::{HoldLeaf, superseded};
use crate::domain::provider::naming::tmux_session_prefix;
use std::sync::{Arc, Mutex};

const CHANNEL: u64 = 69_184_781;

#[derive(Clone, Default)]
struct LogSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn superseded_logs_power_of_two_info_and_complete_debug_per_reason() {
    const CHILD: &str = "ADK_SUPERSEDED_LOG_CHILD";
    let Ok(level) = std::env::var(CHILD) else {
        let test = concat!(
            module_path!(),
            "::superseded_logs_power_of_two_info_and_complete_debug_per_reason"
        );
        let test = test
            .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
            .unwrap();
        for level in ["INFO", "DEBUG"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .env(CHILD, level)
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .env_remove("AGENTDESK_CONFIG")
                .output()
                .unwrap();
            let logs = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            eprintln!("{level} child: {logs}");
            assert!(output.status.success(), "{level} child failed: {logs}");
            assert!(
                logs.contains("1 passed; 0 failed; 0 ignored;"),
                "child must execute exactly one test: {logs}"
            );
        }
        return;
    };

    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_max_level(match level.as_str() {
            "INFO" => tracing::Level::INFO,
            "DEBUG" => tracing::Level::DEBUG,
            _ => panic!("unexpected child level {level}"),
        })
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..1_000 {
            superseded("providers_busy");
        }
        superseded("registry_busy");
    });
    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    let events: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("unbound observation superseded"))
        .collect();
    let repeated: Vec<_> = events
        .iter()
        .filter(|line| line.contains("reason=\"providers_busy\""))
        .collect();
    let count = |line: &&&str| -> u64 {
        line.split("superseded_count=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    let info: Vec<_> = repeated
        .iter()
        .filter(|line| line.trim_start().starts_with("INFO"))
        .map(count)
        .collect();
    assert!(
        info.contains(&2),
        "continued supersessions must retain an INFO trend at count 2"
    );
    assert_eq!(
        info.len(),
        10,
        "1000 supersessions must emit 10 INFO events"
    );
    assert_eq!(info, [1, 2, 4, 8, 16, 32, 64, 128, 256, 512]);
    if level == "DEBUG" {
        assert_eq!(
            repeated.len(),
            1_000,
            "DEBUG must retain every supersession"
        );
        assert_eq!(
            repeated.iter().map(count).collect::<Vec<_>>(),
            (1..=1_000).collect::<Vec<_>>()
        );
        assert_eq!(
            repeated
                .iter()
                .filter(|line| line.trim_start().starts_with("DEBUG"))
                .count(),
            990
        );
    } else {
        assert_eq!(repeated.len(), 10, "INFO must exclude unsampled repeats");
    }
    let other: Vec<_> = events
        .iter()
        .filter(|line| line.contains("reason=\"registry_busy\""))
        .collect();
    assert_eq!(other.len(), 1, "another reason must keep its first warning");
    assert!(other[0].trim_start().starts_with("INFO"));
    assert_eq!(count(&other[0]), 1);
    eprintln!(
        "SUPERSEDED_LOGS level={level} calls=1000 info={} events={} other_info=1",
        info.len(),
        repeated.len()
    );
}

fn claude_candidates() -> Result<Candidates, String> {
    unbound_candidates(
        CHANNEL,
        &ProviderKind::Claude,
        Some("current"),
        &[],
        Ok(vec![]),
        &Ok(None),
    )
}

fn decide(result: Scope, names: Vec<String>, owners: &BTreeMap<String, Option<u64>>) -> Verdict {
    let c = claude_candidates().unwrap();
    let name = c.current.clone().unwrap();
    decide_unbound(
        Ok(c),
        HostScope {
            channel: CHANNEL,
            provider: ProviderKind::Claude,
            name,
            result,
        },
        &Inventory::Sessions(names),
        owners,
    )
}

/// An unowned session of another provider is never this channel's, so it cannot hold its absence.
#[test]
fn foreign_provider_session_does_not_hold_owner_unresolved() {
    let codex = ProviderKind::Codex.build_tmux_session_name("other-channel");
    for (scope, absence) in [
        (Scope::LocalInventory, Absence::LocalInventory),
        (Scope::HerdrFirstCreate, Absence::HerdrFirstCreate),
    ] {
        assert_eq!(
            decide(scope, vec![codex.clone()], &BTreeMap::new()),
            Verdict::Absent(absence)
        );
    }
}

/// Unowned same-provider and provider-less legacy names still hold; a name another channel owns
/// does not.
#[test]
fn same_provider_and_legacy_names_still_hold() {
    let unowned = ProviderKind::Claude.build_tmux_session_name("unowned");
    let legacy = format!("{}-legacyname", tmux_session_prefix());
    let elsewhere = ProviderKind::Claude.build_tmux_session_name("elsewhere");
    let owned = [(elsewhere.clone(), Some(CHANNEL + 1))]
        .into_iter()
        .collect();
    assert_eq!(
        [
            decide(Scope::LocalInventory, vec![unowned], &BTreeMap::new()),
            decide(Scope::HerdrFirstCreate, vec![legacy], &BTreeMap::new()),
            decide(Scope::LocalInventory, vec![elsewhere], &owned),
        ],
        [
            Verdict::Hold("owner_unresolved"),
            Verdict::Hold("owner_unresolved"),
            Verdict::Absent(Absence::LocalInventory),
        ]
    );
}

/// The logged unresolved-owner count uses the same provider namespace as the judgment.
#[test]
fn hold_leaf_log_counts_only_the_channel_provider_namespace() {
    let channel = CHANNEL + 7;
    let codex = ProviderKind::Codex.build_tmux_session_name("other-channel");
    let inventory = Inventory::Sessions(vec![codex]);
    let hold = HoldLeaf::of(
        "candidate_unresolved",
        &claude_candidates(),
        &HostedLookup::Missing,
        &HostedLookup::Missing,
        &inventory,
        &BTreeMap::new(),
    );
    let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
        super::settle(channel, "session_identity_unresolved", Some(&hold));
    });
    let line = logs
        .lines()
        .find(|line| line.contains("unbound hold leaf") && line.contains(&channel.to_string()))
        .unwrap_or_else(|| panic!("hold leaf not logged: {logs}"));
    assert!(line.contains("unresolved_owner_count=0"), "{line}");
}
