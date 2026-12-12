use super::*;
use crate::services::tui_prompt_dedupe::binding_context::{
    PreparedIncarnation, ResumeStart, execution_context,
};

#[test]
fn resumed_pending_after_boot_reads_only_seed_reply_pg() {
    let fx = Fixture::admitted("restart-resume");
    let launcher = Arc::new(Launcher::default());
    let ports = fx.ports(&launcher);
    let original = Mutex::new(None);
    let (result, _) = fx.turn(&HostedRecord::Legacy, &ports, || {
        let Some(nonce) = fx.start_provider(&launcher, true) else {
            return;
        };
        *original.lock().unwrap() = fx.answer(&nonce).map(|(id, path)| (nonce, id, path));
    });
    assert_eq!(result, Ok(()));
    let (old_nonce, id, path) = original.into_inner().unwrap().unwrap();
    let source = binding_events_since(CHANNEL, 0)
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|event| match event.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => Some(source),
            _ => None,
        })
        .unwrap();
    let mut o = ODrive::new();
    let posts = fx.rt.block_on(o.step());
    assert_eq!(posts.iter().filter(|text| text.trim() == "답").count(), 1);
    fx.rig.provider_seen(&context_of(&old_nonce), false);
    let start =
        ResumeStart::capture_for_test("restart-command".into(), CHANNEL, &source, o.store())
            .unwrap();
    assert_eq!(o.captured_through(&source), Some(start.offset));
    let mut context = execution_context("codex", &old_nonce).unwrap();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    context.execution_nonce = nonce.clone();
    context.launch_mode = "resume".into();
    context.expected_native_session_id = Some(id.clone());
    context.resume_start = Some(start.clone());
    let prepared = PreparedIncarnation::create(context).unwrap();
    append(
        &path,
        &[json!({"type":"event_msg","payload":{"type":"session_resumed"}})],
    );
    assert!(std::fs::metadata(&path).unwrap().len() > start.offset);
    let HostedRecord::Known(mut record) = fx.record() else {
        panic!("the original execution bound its source");
    };
    record.execution_nonce = nonce.clone();
    record.expected.as_mut().unwrap().binding_nonce = nonce.clone();
    record.source_ref.execution_nonce = nonce.clone();
    record.source_ref.initial_source = None;
    record.source_ref.baseline_event_seq = None;
    record.state = HostedState::Pending;
    fx.rt
        .block_on(
            sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE channel_id=$2")
                .bind(serde_json::to_value(&record).unwrap())
                .bind(CHANNEL.to_string())
                .execute(&fx.pool),
        )
        .unwrap();
    let kept = crate::services::codex_tui::session::read_codex_tui_launch_options_fingerprint(
        fx.logical(),
    )
    .unwrap();
    crate::services::codex_tui::session::write_codex_tui_launch_options_fingerprint(
        fx.logical(),
        &kept.replacen(&old_nonce, &nonce, 1),
    )
    .unwrap();
    crate::services::tui_prompt_dedupe::reset_state_for_tests();
    crate::services::tui_prompt_dedupe::install_herdr_execution(fx.logical(), &nonce);
    crate::services::tmux_common::spawn_markers::stamp_spawn_markers(fx.logical(), Some(&prepared))
        .unwrap();
    fx.rig.run_provider(&prepared.path, false);
    o.restart();
    let restored = execution_context("codex", &nonce).unwrap();
    assert_eq!(restored.resume_start, Some(start.clone()));
    let (result, messages) = fx.turn(&HostedRecord::Known(record), &ports, || {
        if !wait_for(&fx.finished, "the restored seed", || {
            fx.rig.sends().len() == 4
        }) {
            return;
        }
        let envelope = HookBindingEnvelope::capture_from_env("codex", |key| {
            (key == "AGENTDESK_BINDING_CONTEXT").then(|| prepared.path.as_os_str().to_owned())
        });
        let payload = json!({"session_id":id,"source":"resume","hook_event_name":"SessionStart",
            "cwd":fx.cwd,"transcript_path":path});
        let uri = format!("/hooks/codex/SessionStart?session_id={id}");
        fx.started.store(true, Ordering::SeqCst);
        assert_eq!(
            fx.ingress
                .send_envelope(&uri, &payload, None, Some(&envelope.encode().unwrap()))
                .0,
            202
        );
        append(&path, &turn_lines("restart-seed", "NEW_SEED_REPLY"));
    });
    assert_eq!(
        result,
        Ok(()),
        "Resume must bind instead of waiting for Startup"
    );
    assert!(messages.iter().any(|message| matches!(
        message,
        StreamMessage::ProviderProcessResumed { session_id } if session_id == &id
    )));
    assert_eq!(texts(&messages), ["NEW_SEED_REPLY"]);
    assert_eq!(fx.row(), Some(HostedState::Bound));
    assert_eq!(
        crate::services::codex_tui::session::read_codex_tui_rollout_marker(fx.logical())
            .unwrap()
            .rollout_start_offset,
        Some(start.offset),
        "startup metadata must not move the seed's durable boundary",
    );
    assert_eq!(
        launcher.creates.load(Ordering::SeqCst),
        1,
        "boot reuses Pending"
    );
    let posts = fx.rt.block_on(o.step());
    assert_eq!(
        posts.iter().filter(|text| text.trim() == "답").count(),
        1,
        "historical O output is not posted twice"
    );
    assert_eq!(
        posts
            .iter()
            .filter(|text| text.trim() == "NEW_SEED_REPLY")
            .count(),
        1
    );
}

#[test]
fn residual_physical_end_posts_unsealed_codex_body_once_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
    use crate::services::discord::{self, inflight, recovery_engine::herdr_row_end::row_end_pass};
    use crate::services::tui_o::writer::{binding::BindingLog, test_support};
    use crate::services::tui_o::{cutover, shadow::ShadowProvider, store::restart_end};
    use crate::services::tui_prompt_dedupe::binding_events;
    let fx = Fixture::admitted("residual");
    let o = test_support::Harness::new();
    o.channel().set_binding_checkpoint(0).unwrap();
    o.gate.acquired();
    let root = o._runtime.path();
    let _env = Guard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root);
    let _registry = fx.rig.registry_on_this_thread();
    let _switch = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    let _channels = cutover::test_override::force_channels(&[(CHANNEL, CodexTui)]);
    let generation = discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "1").unwrap();
    let launcher = Arc::new(Launcher::default());
    let log_root = binding_events::test_root().unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .on_thread_start(move || binding_events::set_test_root(Some(&log_root)))
        .enable_all()
        .build()
        .unwrap();
    let mut shared = rt.block_on(async { stop_runtime(&fx) });
    let own = Arc::get_mut(&mut shared).unwrap();
    own.provider = ProviderKind::Codex;
    own.restart.current_generation = discord::runtime_store::process_generation();
    own.restart.reconcile_done.store(true, Ordering::Release);
    let _ = fx.turn(&HostedRecord::Legacy, &fx.ports(&launcher), || {
        let nonce = fx.start_provider(&launcher, true).unwrap();
        assert!(wait_for(&fx.finished, "prompt", || fx.rig.sends().len() == 2));
        let actor = fx.cancel.lock().unwrap().clone();
        mailbox_turn(&fx, &shared, actor.clone());
        let session = uuid::Uuid::new_v4().to_string();
        let path = fx.rollout(&session);
        let mut row = inflight::InflightTurnState::new(ProviderKind::Codex, CHANNEL, None, 7, CHANNEL + 1, 0, "질문".into(), Some(session.clone()), Some(fx.logical().into()), Some(path.display().to_string()), None, 0);
        row.runtime_kind = Some(CodexTui);
        row.turn_nonce = actor.turn_nonce().map(str::to_owned);
        inflight::save_inflight_state(&row).unwrap();
        assert_eq!(fx.session_start(&context_of(&nonce), &session, &path), 202);
        append(&path, &[json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t",
            "item":{"type":"AgentMessage","id":"msg_k","content":[{"type":"Text","text":"remaining body"}]}}})]);
        assert!(wait_for(&fx.finished, "turn start", || actor.herdr_interrupt_state().unwrap().turn_start.get().is_some()));
        rt.block_on(async {
            let (log, _rest) = discord::shared_state::test_rest::recording_mock(101, CHANNEL).await;
            let (stop, task) = test_support::spawn_with(o.writer(), ShadowProvider::Codex, Arc::new(BindingLog));
            let len = path.metadata().unwrap().len();
            tokio::time::timeout(LIMIT, async {
                while !o.channel().cursors().any(|c| c.captured_through == len) {
                    tokio::task::yield_now().await;
                }
                assert!(o.port.posts().is_empty());
                fx.rig.show_panes(&[PANE]);
                fx.rig.foreground(&[session_host::herdr_socket_rig_tests::SHELL]);
                fx.rig.provider_seen(&context_of(&nonce), false);
                while !actor.is_completion_cleanup() {
                    row_end_pass(&shared, &ProviderKind::Codex).await;
                    tokio::task::yield_now().await;
                }
            }).await.unwrap_or_else(|_| panic!("captured={}, posts={:?}, ends={:?}, alarms={:?}",
                o.channel().cursors().any(|c| c.captured_through == len), o.port.posts(), restart_end::read_durable(root, CHANNEL).map(|ends| ends.len()), o.alarms.taken()));
            test_support::halt(stop, task).await;
            assert_eq!(restart_end::read_durable(root, CHANNEL).unwrap().len(), 1);
            assert_eq!(o.port.posts(), ["remaining body"]);
            assert!(log.lock().unwrap().is_empty());
            assert!(inflight::load_inflight_state_read_only(&ProviderKind::Codex, CHANNEL).is_none());
        });
    });
}
