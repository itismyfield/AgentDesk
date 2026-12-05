use super::*;

#[test]
fn consent_peer_factory_selects_registered_endpoint_without_dialling() {
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::session_host::herdr::{
        launch_host::SocketHerdrLaunchHost, model::HerdrEndpoint, transport::HerdrSocketConfig,
    };
    let endpoint =
        HerdrEndpoint::new("one", "primary", Path::new("/fixture/socket"), "adk").unwrap();
    let host = SocketHerdrLaunchHost::new(vec![endpoint], HerdrSocketConfig::default());
    let mut launch = HerdrLaunchEndpoint {
        execution_node: "one".into(),
        config_key: "primary".into(),
        socket_addr: "/fixture/socket".into(),
        herdr_session: "adk".into(),
    };
    assert!(
        host.consent_source(&launch).is_some(),
        "consent_current_peer_factory_contract"
    );
    launch.config_key = "other".into();
    assert!(
        host.consent_source(&launch).is_none(),
        "consent_current_peer_factory_contract"
    );
}
