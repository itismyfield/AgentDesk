use super::*;
use crate::services::session_host::herdr::contract::ServerWitness;

fn consent() -> Consent {
    Consent {
        schema: 1,
        key: super::super::ConsentKey {
            node: "execution-node".into(),
            user: 501,
            socket: "/fixture/socket".into(),
            named_session: "agentdesk".into(),
            config: "/private/home/config.toml".into(),
            target: "/target/config.toml".into(),
        },
        preview: super::super::Preview {
            revision: 1,
            witness: ServerWitness::for_test(7),
            target_hash: [1; 32],
            chain_hash: [2; 32],
            checker_hash: [3; 32],
        },
        owner: 1,
        bot: 2,
        provider: "claude".into(),
        channel: 3,
        message: 0,
        card: CardState::Reserved,
        nonce: "opaque_nonce-123".into(),
        expires: 1900,
        state: State::Pending,
        decision: None,
        intents: Vec::new(),
        apply: None,
        launch: None,
        settlements: Vec::new(),
        intent_previews: Vec::new(),
        history: Vec::new(),
    }
}

#[test]
fn card_parser_rejects_other_handlers_versions_paths_and_extra_fields() {
    for invalid in [
        "legacy:yes",
        "hresume:v2:nonce:yes",
        "hresume:v1::yes",
        "hresume:v1:/path:yes",
        "hresume:v1:nonce:yes:extra",
        "hresume:v1:nonce:approve",
        "hresume:v1:한글:no",
    ] {
        assert!(
            parse(invalid).is_none(),
            "card_strict_custom_id_contract: {invalid}"
        );
    }
    assert!(parse(&format!("hresume:v1:{}:yes", "x".repeat(65))).is_none());
    let mut consent = consent();
    consent.nonce = "/private/path".into();
    assert!(render(&consent).is_err());
}
