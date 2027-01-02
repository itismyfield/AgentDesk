use std::future::Future;
use std::sync::Arc;

use poise::serenity_prelude as serenity;

pub(crate) use crate::services::chat::krx_tui_o_test_host::repost_probe_support::{
    CHANNEL, Fake, absent_evidence,
};
use crate::services::chat::outbound::answer_port::GatewayPort;
use crate::services::tui_o::repost::probe::evidence::RunScope;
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
    let (verdict, _) = confirm::settle(&legacy, CHANNEL, ANCHOR, PAYLOAD, false, &[]).await;
    assert!(
        matches!(verdict, confirm::Verdict::Unresolved(_)),
        "{verdict:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn saved_floor_requires_an_independent_read_and_permission_on_both_passes() {
    use crate::services::chat::krx_tui_o_test_host::repost_probe_support::{known, message};
    use crate::services::tui_o::repost::identity::{PieceKey, payload_sha256};
    use crate::services::tui_o::repost::probe::evidence::{
        EvidenceScope, FIRST_PASS_AFTER, SECOND_PASS_AFTER,
    };
    use crate::services::tui_o::repost::probe::matcher::ObservedMessage;
    use crate::services::tui_o::repost::probe::{ProbeRead, ProbeSession, Progress};
    use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
    use crate::services::tui_o::store::agy_delivery::HistoryFloor;
    use std::num::NonZeroU64;
    use tokio::time::{Instant, advance};

    struct Reads {
        by_id: ObservedMessage,
        listed: Vec<ObservedMessage>,
        allowed: bool,
    }
    impl ProbeRead for Reads {
        fn credentials(&self) -> String {
            "creds".into()
        }

        async fn message(&self, _: u64, _: u64) -> Result<Option<ObservedMessage>, String> {
            Ok(Some(self.by_id.clone()))
        }

        async fn recorded_floor(
            &self,
            _: u64,
            floor: HistoryFloor,
        ) -> Result<Option<ObservedMessage>, String> {
            if !self.allowed {
                return Err("permission denied".into());
            }
            Ok(matches!(floor, HistoryFloor::After(_)).then(|| self.by_id.clone()))
        }

        async fn history(
            &self,
            _: u64,
            _: Option<u64>,
            _: u8,
        ) -> Result<Vec<ObservedMessage>, String> {
            Ok(self.listed.clone())
        }
    }
    let run = run("first reply");
    let scope = EvidenceScope {
        key: PieceKey::new(
            UnitKey {
                channel_id: CHANNEL,
                provider: ShadowProvider::Claude,
                native_key: "first".into(),
                kind: UnitKind::Body,
            },
            0,
        )
        .unwrap(),
        sender_id: BOT,
        original_anchor: 0,
        row_revision: 0,
        checked_slots: vec![0],
        run: run.clone(),
        payload_sha256: payload_sha256(PAYLOAD),
        echo_sha256: payload_sha256(PAYLOAD),
        identity_version: 1,
        split_version: 1,
        matcher_version: 3,
    };
    let user = message(ANCHOR, BOT + 1, PAYLOAD);
    let after = HistoryFloor::After(NonZeroU64::new(ANCHOR).unwrap());
    let reads = || Reads {
        by_id: user.clone(),
        listed: vec![user.clone()],
        allowed: true,
    };
    let open = |floor| {
        ProbeSession::for_recorded_attempt(
            scope.clone(),
            Instant::now() - FIRST_PASS_AFTER,
            Some(floor),
        )
    };
    let snapshot = known();
    let first = async |session: &mut ProbeSession, reader: &Reads| {
        session.advance(reader, &run, &snapshot).await
    };
    let mut legacy = ProbeSession::new(
        scope.clone(),
        vec![ANCHOR],
        Instant::now() - FIRST_PASS_AFTER,
    );
    assert!(matches!(
        first(&mut legacy, &reads()).await,
        Progress::Incomplete(_)
    ));
    for reader in [
        Reads {
            by_id: message(ANCHOR + 1, BOT + 1, PAYLOAD),
            ..reads()
        },
        Reads {
            by_id: ObservedMessage {
                channel_id: CHANNEL + 1,
                ..user.clone()
            },
            ..reads()
        },
        Reads {
            listed: vec![],
            ..reads()
        },
        Reads {
            listed: vec![ObservedMessage {
                channel_id: CHANNEL + 1,
                ..user.clone()
            }],
            ..reads()
        },
        Reads {
            allowed: false,
            ..reads()
        },
    ] {
        let mut session = open(after);
        assert!(matches!(
            first(&mut session, &reader).await,
            Progress::Incomplete(_)
        ));
    }
    for floor in [after, HistoryFloor::Empty] {
        let mut session = open(floor);
        let mut reader = reads();
        assert!(matches!(
            first(&mut session, &reader).await,
            Progress::FirstPassDone { .. }
        ));
        advance(SECOND_PASS_AFTER).await;
        reader.allowed = false;
        assert!(matches!(
            first(&mut session, &reader).await,
            Progress::Incomplete(_)
        ));
    }
}
