pub(crate) use crate::services::discord::krx_tui_o_test_host::repost_probe_support::{
    Fake, absent_evidence,
};
use crate::services::tui_o::repost::io::probe::evidence::RunScope;

pub(crate) fn run(name: &str) -> RunScope {
    RunScope {
        holder: "node-a".into(),
        run: name.into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}

#[tokio::test(start_paused = true)]
async fn legacy_confirmation_without_a_known_post_remains_unresolved() {
    let gateway = GatewayPort::new(Arc::new(serenity::Http::new("test-token")), BOT);
    let legacy = Legacy(gateway);
    // Without a known post to read back, an empty history proves nothing.
    let verdict = confirm::settle(&legacy, CHANNEL, ANCHOR, PAYLOAD, false, &[]).await;
    assert!(
        matches!(verdict, confirm::Verdict::Unresolved(_)),
        "{verdict:?}"
    );
}
