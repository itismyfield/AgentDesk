use agentdesk::router_test_support::intake_gate::busy_inject::{Gate, parse};

/// Only `*` or a list of channel ids opens the gate; anything unreadable keeps it shut.
#[test]
fn the_gate_opens_only_on_all_or_a_readable_channel_list() {
    let parsed = [
        None,
        Some(""),
        Some(" * "),
        Some("7, 8 9"),
        Some("7,x"),
        Some("all"),
    ]
    .map(parse);
    let listed = Gate::Channels([7, 8, 9].into_iter().collect());
    let expected = [
        Gate::Off,
        Gate::Off,
        Gate::All,
        listed,
        Gate::Off,
        Gate::Off,
    ];
    assert_eq!(parsed, expected);
}
