use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};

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
