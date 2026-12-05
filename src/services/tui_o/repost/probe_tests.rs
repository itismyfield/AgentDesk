use std::future::Future;
use std::sync::Arc;

use poise::serenity_prelude as serenity;

pub(crate) use crate::services::discord::krx_tui_o_test_host::repost_probe_support::{
    CHANNEL, Fake, absent_evidence,
};
use crate::services::discord::krx_tui_o_test_host::repost_probe_support::{known, message};
use crate::services::discord::outbound::o_writer_io::GatewayPort;
use crate::services::tui_o::repost::identity::{IDENTITY_VERSION, SPLIT_VERSION, payload_sha256};
use crate::services::tui_o::repost::io::probe::evidence::{EvidenceScope, RunScope};
use crate::services::tui_o::repost::io::probe::matcher::{
    Attribution, match_observations_with_fallback,
};
use crate::services::tui_o::repost::o_piece_attempts::{AttemptKind, AttemptResult, AttemptRow};
use crate::services::tui_o::repost::o_piece_delivery::{AdmittedBy, DeliveryRow, PieceKey};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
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

#[test]
fn an_attributed_fallback_cannot_claim_a_repost_by_exact_content() {
    let unit = UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: "fallback-attribution".into(),
        kind: UnitKind::Body,
    };
    let run = run("fallback-attribution");
    let row = DeliveryRow {
        key: PieceKey::new(unit, 0).unwrap(),
        payload: PAYLOAD.into(),
        payload_sha256: payload_sha256(PAYLOAD),
        identity_version: IDENTITY_VERSION,
        split_version: SPLIT_VERSION,
        original_anchor: ANCHOR,
        sender_id: BOT,
        admitted_by: AdmittedBy::Uncertain,
        origin_serial: 3,
        origin_node: run.holder.clone(),
        failure: None,
        conflict_sha256: None,
        revision: 3,
    };
    let attempts = [AttemptRow {
        slot: 0,
        kind: AttemptKind::Original,
        result: Some(AttemptResult::Uncertain),
    }];
    let scope = EvidenceScope::of(&row, &attempts, &run).unwrap();
    let fallback = message(450, BOT, PAYLOAD);
    let posted = message(451, BOT, PAYLOAD);
    let mut into = Attribution::default();
    match_observations_with_fallback(&scope, &known(), [&fallback, &posted], &mut into, |m| {
        m.id == fallback.id
    });
    assert_eq!(into.found.keys().copied().collect::<Vec<_>>(), [posted.id]);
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
    let verdict = confirm::settle(&legacy, CHANNEL, ANCHOR, PAYLOAD, false, &[]).await;
    assert!(
        matches!(verdict, confirm::Verdict::Unresolved(_)),
        "{verdict:?}"
    );
}
