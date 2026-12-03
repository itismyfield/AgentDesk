//! Real proof history and source identities bound scoped restoration.

use super::*;
use crate::services::tui_o::cutover::test_override;
use futures::FutureExt;

fn next_context(root: &Path, policy: &str) -> BindingContext {
    let mut next = context(root, CANARY_TMUX, policy);
    next.host = dedupe::binding_context::stable_host_identity();
    next.first_prompt_digest = Some(format!("sha256:{:x}", Sha256::digest(b"warm proof input")));
    next
}

fn publish_context(next: &BindingContext) {
    PreparedIncarnation::create(next.clone()).unwrap();
    publish_nonce(next);
    dedupe::register_tmux_channel(CANARY_TMUX, CANARY_CHANNEL);
    dedupe::set_codex_delivery_permission_for_tests(
        next,
        dedupe::CodexDeliveryPermissionForTests::Allowed,
    );
}

fn hook(next: &BindingContext, id: &str, path: &Path, event: &str) {
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(next.clone().into()),
        observed: ObservedHookProcess::default(),
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
    let mut payload = serde_json::json!({"session_id":id,"transcript_path":path});
    if event == "session_start" {
        payload["source"] = "startup".into();
    } else {
        payload["prompt"] = "warm proof input".into();
    }
    let ingress =
        crate::services::claude_tui::hook_server::observation_ingress::observe_binding_hook(
            "codex",
            event,
            Some(id),
            Some(id),
            &payload,
            &headers,
        );
    assert!(!ingress.refused_for_test(), "{event}: {ingress:?}");
}

fn metadata(next: &BindingContext, id: &str, path: &Path, root: &Path) {
    let at = (next.created_at + chrono::Duration::seconds(1)).to_rfc3339();
    let row = serde_json::json!({"type":"session_meta", "timestamp":at,
        "payload":{"id":id,"timestamp":at,"cwd":root,"source":"cli","originator":"codex_cli_rs"}});
    let prompt = serde_json::json!({"type":"response_item", "payload":{
        "type":"message", "role":"user", "content":[{"type":"input_text", "text":"warm proof input"}]}});
    std::fs::write(path, format!("{row}\n{prompt}\n")).unwrap();
}

fn old_harness(source: &SourceId) -> Harness {
    let harness = Harness::build_channel(CANARY_CHANNEL, |_| {
        vec![InitSource {
            source_id: source.clone(),
            delivery_start: std::fs::metadata(&source.path).unwrap().len(),
            prefix_hash: hex::encode(Sha256::digest(std::fs::read(&source.path).unwrap())),
        }]
    });
    harness.gate.acquired();
    let checkpoint = dedupe::binding_events::binding_events_since(CANARY_CHANNEL, 0)
        .unwrap()
        .last()
        .unwrap()
        .seq;
    harness
        .channel()
        .set_binding_checkpoint(checkpoint)
        .unwrap();
    harness
}

#[derive(Clone, Copy)]
enum Case {
    Preproof,
}

async fn exercise(case: Case) {
    let _environment = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _dedupe = DedupeGuard::acquire();
    let (root, _env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    let _scope = ScopeFixture::new();
    let _tmux = crate::services::provider_teardown::test_support::FakeTmux::install(CANARY_TMUX);
    dedupe::reset_state_for_tests();
    dedupe::binding_events::set_test_root(Some(root.path()));
    let (_, old) = proven(root.path());
    assert!(dedupe::clear_relaunch::fresh_scope_eligible(CANARY_CHANNEL));
    let harness = old_harness(&old);
    let old_cursor = harness.channel().cursor(&old).unwrap().clone();
    let mut old_bytes = std::fs::read(&old.path).unwrap();
    match case {
        Case::Preproof => {
            let next = next_context(root.path(), "verified");
            publish_context(&next);
            let id = uuid::Uuid::new_v4().to_string();
            let path = next
                .provider_root
                .as_ref()
                .unwrap()
                .join(format!("rollout-{id}.jsonl"));
            hook(&next, &id, &path, "session_start");
            let pending = dedupe::binding_events::codex::read_ownership(&next).unwrap();
            assert!(pending.verified.is_none());
            assert_eq!(pending.pending.len(), 1);
            let root_seq = pending.pending[0].seq;
            assert_eq!(
                dedupe::binding_events::codex::latest_ownership(CANARY_CHANNEL, CANARY_TMUX)
                    .unwrap()
                    .unwrap()
                    .1,
                next.execution_nonce
            );
            let io =
                crate::services::codex::actual_submit_tests::source_io::Watch::start(&old.path);
            let writer = harness.writer();
            let selection = writer.suspension_for_test();
            let (stop, stopped) = watch::channel(false);
            let (resumed, ready) = watch::channel(false);
            let actor = tokio::spawn(run_channel(
                writer,
                ShadowProvider::Codex,
                Arc::new(ChannelBindingLog::new(
                    CANARY_CHANNEL,
                    ShadowProvider::Codex,
                )),
                stopped,
                resumed,
            ));
            polls(4).await;
            let initial_empty = selection.is_empty();
            let initial_nonce = selection.nonce();
            let initial_ready = *ready.borrow();
            let initial_posts = harness.port.posts();
            let progressed = std::panic::AssertUnwindSafe(async {}).catch_unwind().await;
            stop.send(true).unwrap();
            assert_eq!(actor.await.unwrap(), None);
            if let Err(panic) = progressed {
                std::panic::resume_unwind(panic);
            }
            assert!(
                initial_empty,
                "an exact current context/marker without proof installed a suspension"
            );
            assert_eq!(
                initial_nonce, None,
                "pre-proof scope nonce must remain absent"
            );
            assert!(!initial_ready);
            assert!(initial_posts.is_empty());
            assert_eq!(
                io.stats().read_bytes,
                0,
                "pre-proof and scoped resume must not read the old body"
            );
        }
    }
    assert_eq!(harness.channel().cursor(&old), Some(&old_cursor));
    assert_eq!(std::fs::read(&old.path).unwrap(), old_bytes);
    dedupe::binding_events::forget_channel_for_tests(CANARY_CHANNEL);
    dedupe::binding_events::set_test_root(None);
    dedupe::reset_state_for_tests();
}

#[tokio::test(start_paused = true)]
async fn current_context_and_nonce_without_proof_keep_selection_empty_and_old_body_unread() {
    if test_override::isolated_binding_case(concat!(
        module_path!(),
        "::current_context_and_nonce_without_proof_keep_selection_empty_and_old_body_unread"
    )) {
        exercise(Case::Preproof).await;
    }
}
