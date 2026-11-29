use super::*;
use crate::domain::provider::naming::tmux_session_prefix;

const CHANNEL: u64 = 69_184_781;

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
    let hold = hold_leaf::HoldLeaf::of(
        "candidate_unresolved",
        &claude_candidates(),
        &HostedLookup::Missing,
        &HostedLookup::Missing,
        &inventory,
        &BTreeMap::new(),
    );
    let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
        hold_leaf::settle(channel, "session_identity_unresolved", Some(&hold));
    });
    let line = logs
        .lines()
        .find(|line| line.contains("unbound hold leaf") && line.contains(&channel.to_string()))
        .unwrap_or_else(|| panic!("hold leaf not logged: {logs}"));
    assert!(line.contains("unresolved_owner_count=0"), "{line}");
}
