//! A pre-deployment thread keeps its running Legacy turn after a refused late handoff.
use super::*;
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::tui_o::channel_policy;

pub(super) fn child_boot(
    f: &Fixture,
) -> (
    test_override::ChannelsGuard,
    crate::services::tui_o::channel_policy::Candidate,
) {
    let mut config = super::super::late_host::config(false);
    const PARENT: u64 = 8_118_021;
    config = serde_json::from_value({
        let mut value = serde_json::to_value(config).unwrap();
        value["tui_o"]["writer"]["channels"] = serde_json::json!([PARENT]);
        value["agents"][0]["channels"]["claude"]["id"] = PARENT.to_string().into();
        value
    })
    .unwrap();
    let boot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, |channels, _| {
            Ok(channel_policy::stored(
                Some(f.harness._runtime.path()),
                channels,
            ))
        })
        .unwrap();
    boot.reserve_boot_children(&[(CHANNEL, PARENT)]);
    let thread = serde_json::from_value(serde_json::json!({
        "id": CHANNEL.to_string(), "parent_id": PARENT.to_string(), "type": 11, "name": "fixture"
    }))
    .unwrap();
    assert!(boot.resolve_child_for_test(
        CHANNEL,
        VerifiedSurface::from_discord_for_test(&thread, ClaudeTui).unwrap(),
        false
    ));
    let candidate = boot.output_candidate_for_test(CHANNEL).unwrap();
    crate::config_live_reload::install(config);
    (test_override::force_boot(boot), candidate)
}
