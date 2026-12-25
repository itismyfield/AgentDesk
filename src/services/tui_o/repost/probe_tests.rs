use std::future::Future;
use std::sync::Arc;

use poise::serenity_prelude as serenity;

pub(crate) use crate::services::discord::krx_tui_o_test_host::repost_probe_support::{
    CHANNEL, Fake, absent_evidence,
};
use crate::services::discord::outbound::o_writer_io::GatewayPort;
use crate::services::tui_o::repost::io::probe::evidence::RunScope;
use crate::services::tui_o::writer::{DiscordPort, PostOutcome, SeenMessage, confirm};

const BOT: u64 = 42;
const ANCHOR: u64 = 100;
const PAYLOAD: &str = "조각 본문 ```code```";

pub(crate) fn run(name: &str) -> RunScope {
    RunScope {
        holder: "node-a".into(),
        run: name.into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}

struct Legacy(GatewayPort);

impl DiscordPort for Legacy {
    fn bot_id(&self) -> u64 {
        BOT
    }

    fn post(&self, _: u64, _: String) -> impl Future<Output = PostOutcome> + Send + 'static {
        std::future::pending()
    }

    async fn history_after(&self, _: u64, _: u64) -> Result<Vec<SeenMessage>, String> {
        Ok(Vec::new())
    }

    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<SeenMessage>, String>> + Send {
        self.0.message(channel, id)
    }
}

#[tokio::test(start_paused = true)]
async fn legacy_confirmation_without_a_known_post_remains_unresolved() {
    let gateway = GatewayPort::new(Arc::new(serenity::Http::new("test-token")), BOT);
    let legacy = Legacy(gateway);
    // Without a known post to read back, an empty history proves nothing.
    let (verdict, _) = confirm::settle(&legacy, CHANNEL, ANCHOR, PAYLOAD, false, &[]).await;
    assert!(
        matches!(verdict, confirm::Verdict::Unresolved(_)),
        "{verdict:?}"
    );
}
