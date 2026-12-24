//! Entries into a channel the input owner holds, through the real route and kickoff: each reaches
//! the owner and runs none of the legacy steps.
use super::*;
use crate::services::discord::health::{HerdrReadyChannel, claim_kinded};
use crate::services::discord::queue_io::input_owner::admission::{AdmissionState, status};
use crate::services::discord::queue_io::input_owner::ingress;
use crate::services::discord::queue_io::input_owner::routine::synthetic_original;

#[tokio::test(flavor = "current_thread")]
async fn an_owner_channel_http_start_is_admitted_by_the_owner_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _herdr = HerdrReadyChannel::claude(7_272_582);
    let fixture = Fixture::build(7_272_582, "all").await;
    // A booted process has settled its generation; a synthetic original is of that generation.
    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let channel = fixture.channel.get();
    let user_turn = crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent;
    let _held = claim_kinded(&fixture.shared, channel, user_turn).await;
    let prompt = "start through the owner";
    let request = Request::builder()
        .method(Method::POST)
        .uri("/agents/s2b-head-agent/turn/start")
        .header("content-type", "application/json")
        .extension(crate::server::routes::auth::loopback_peer())
        .body(Body::from(json!({ "prompt": prompt }).to_string()))
        .unwrap();
    let takes_start = || ingress::takes_start(&ProviderKind::Claude, channel);
    assert!(!takes_start());
    let response = ingress::DEFAULT_ADOPTION
        .scope((), async {
            ingress::ADOPTS
                .scope(false, async {
                    assert!(!takes_start());
                    let adopted =
                        ingress::adopt(&fixture.shared, &ProviderKind::Claude, fixture.channel)
                            .await;
                    assert_eq!(adopted, Ok(false));
                })
                .await;
            assert!(!ingress::takes_start(&ProviderKind::Antigravity, channel));
            fixture.app.clone().oneshot(request).await.unwrap()
        })
        .await;
    assert!(!takes_start());
    let code = response.status();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert!(code.is_success(), "{code} {body}");
    assert_eq!(body["status"], "accepted", "{body}");
    let turn_id = body["turn_id"].as_str().unwrap();
    let (_, ticket) = synthetic_original(turn_id, channel, prompt, 1).unwrap();
    let mailbox = fixture.shared.mailbox(fixture.channel);
    assert_eq!(
        status(&mailbox, &ticket).await,
        Ok(AdmissionState::Committed)
    );
    assert_eq!(
        fixture.pane.tmux_calls(),
        0,
        "the legacy start typed nothing"
    );
}
