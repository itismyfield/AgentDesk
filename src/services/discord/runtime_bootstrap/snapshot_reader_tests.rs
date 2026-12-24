use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};

#[cfg(unix)]
#[test]
fn http_input_bypasses_acp_only_without_a_direct_or_parent_endpoint() {
    use crate::services::imsg_reply::agy_input;

    isolated(|| {
        let mut config = crate::config::Config::default();
        config.agy_acp.enabled = true;
        crate::services::agy_acp::install(&config);
        let _hosts = crate::config::session_hosts::force_for_test(Some("home"), &[(42, "home")]);
        agy_input::install_writer_lookup(agy_imessage_writer);
        let gate =
            |channel, parent| agy_input::selected(&ProviderKind::Antigravity, channel, parent);
        assert!(gate(41, 41).is_none());
        assert!(gate(41, 43).is_none());
        assert!(gate(42, 42).unwrap().ready.is_none());
        assert!(gate(41, 42).unwrap().ready.is_none());
    });
}

#[test]
fn bot_boot_modules_keep_the_installed_config() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.install(
            "server: {}\n",
            "server: {}\ncluster: {enabled: true, role: runner, runtime_profile: runner, intake_routing: {enabled: true, mode: observe}}\n",
        );
        assert!(
            bot_boot_settings()
                .cluster
                .runtime_profile
                .modules()
                .gateway
        );
        fixture.reload();
        assert!(
            !bot_boot_settings()
                .cluster
                .runtime_profile
                .modules()
                .gateway
        );
    });
}
