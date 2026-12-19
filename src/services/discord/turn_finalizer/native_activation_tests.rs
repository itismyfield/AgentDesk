use super::*;
use crate::services::discord::{
    inflight::{self, removal::persist_native_boot_record},
    turn_finalizer::native_prepare::adopt_legacy,
};
use crate::services::tui_input::human_frame::history::v2::{Registry, native::RestoredRecord};
use crate::services::turn_orchestrator::{
    DecisionHeld, native_settlement::StoreError, queued_head::v2::Owner, v2_queue,
};
use std::{cell::OnceCell, fs};

async fn legacy_turn(
    base: &Path,
    shared: &Arc<SharedData>,
    channel: u64,
) -> (PathBuf, RestoredRecord, RestoredRecord) {
    let (logical, nonce, session, path) = launch(base, channel);
    let (mailbox, key, _) = reserve(shared, channel, &logical, &nonce, &session, &path).await;
    let id = ChannelId::new(channel);
    let (queue, namespace) =
        v2_queue(&persistence_context(shared, &ProviderKind::Claude, id), id).unwrap();
    let input = mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            drop(owner.arm_bootstrap(&key, 1)?);
            Ok(serde_json::to_value(owner.snapshot.head_injection.as_ref().unwrap()).unwrap())
        })
        .await
        .unwrap();
    let history = Registry::at(base.join("runtime").join(format!("prior-{channel}.json")));
    let key = json!({"identity":input["identity"], "attempt":input["attempt"]});
    let intent =
        serde_json::from_value(input["payload"]["attribution"]["native_intent"].clone()).unwrap();
    history.prepare(&namespace, &input).unwrap();
    history
        .prepare_native_intent(&namespace, &key, channel, &intent)
        .unwrap();
    let ticket = history.native_ticket(&namespace, &key).unwrap();
    let bindings = ChannelBindingLog::new(channel, ShadowProvider::Claude);
    let pin = verified_pin(&ticket, &bindings).unwrap();
    let early = history.native_boot_record(&namespace, &ticket).unwrap();
    history.note_native_any_key(&namespace, &ticket).unwrap();
    write_transcript(&path, &session);
    resolve_pending(channel, &bindings, &ticket, &pin).unwrap();
    let verified =
        bound_source(&bindings.binding_history(channel).unwrap(), &ticket, &pin).unwrap();
    let source = Source {
        target: key["attempt"]["target"].clone(),
        provider: "claude".into(),
        session_id: session.clone(),
        transcript: path.clone(),
        file: [verified.dev, verified.ino],
        offset: pin.offset,
        binding_watermark: None,
    };
    history
        .bind_native_source(&namespace, &ticket, &source)
        .unwrap();
    let ticket = history.native_ticket(&namespace, &key).unwrap();
    let episode = ticket.owning_episode.as_ref().unwrap();
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        episode.user_message_id,
        episode.user_message_id,
        "cold request".into(),
        Some(session),
        Some(logical),
        Some(path.display().to_string()),
        None,
        0,
    );
    row.born_generation = episode.generation;
    row.turn_nonce = Some(episode.turn_nonce.clone());
    row.hosted_execution_nonce = Some(nonce);
    inflight::save_inflight_state(&row).unwrap();
    (
        queue,
        early,
        history.native_boot_record(&namespace, &ticket).unwrap(),
    )
}

#[tokio::test]
async fn native_9837_later_busy_channel_preserves_rollback_and_retry() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let base = runtime.path().canonicalize().unwrap();
    let _bindings = BindingRoot::enter(Some(&base));
    let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let mut inputs = std::collections::BTreeMap::new();
    for channel in [91, 92] {
        let (queue, _, record) = legacy_turn(&base, &shared, channel).await;
        let bytes = fs::read(&queue).unwrap();
        let evidence = record.evidence().unwrap();
        let ordinal = legacy_ordinal(&evidence.ticket).unwrap();
        inputs.insert(channel, (queue, bytes, (evidence, ordinal)));
    }
    let namespace = format!("claude/{}", shared.token_hash);
    drop(shared);
    let first = OnceCell::new();
    let result = ActivationRoot::activate_with(&root, &base, &namespace, |active| {
        active.adopt_legacy_queues(
            |channel| *first.get_or_init(|| channel) != channel,
            |channel| Some(inputs[&channel].2.clone()),
        )
    });
    assert!(matches!(result, Err(StoreError::Unconfirmed(_))));
    let (queue, before, (reg, _)) = &inputs[first.get().unwrap()];
    let ino = reg.ticket.source.as_ref().unwrap().file[1];
    let directory = base.join("runtime/native-settlement");
    let preserved = fs::read(queue).unwrap() == *before;
    let pinned = directory
        .join("source-addresses")
        .join(ino.to_string())
        .exists();
    assert!(
        !directory
            .join(namespace.replace('/', "~"))
            .join("activation")
            .exists()
    );
    let active = ActivationRoot::activate_with(&root, &base, &namespace, |active| {
        active.adopt_legacy_queues(|_| false, |_| None)
    })
    .unwrap();
    assert!(active.protected_channels().unwrap().is_empty());
    let restored = Owner::adopt(queue.clone(), namespace).unwrap();
    let message = reg.ticket.owning_episode.as_ref().unwrap().user_message_id;
    assert_eq!(
        (preserved, pinned, restored.decision_held(message, "")),
        (true, false, DecisionHeld::Unconfirmed)
    );
}

#[tokio::test]
async fn native_9837_latest_custody_revision_recovers_a_keyed_primary() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let base = runtime.path().canonicalize().unwrap();
    let _bindings = BindingRoot::enter(Some(&base));
    let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let (queue, early, late) = legacy_turn(&base, &shared, 91).await;
    let (_, _, control) = legacy_turn(&base, &shared, 92).await;
    drop(shared);
    for record in [&early, &late, &control] {
        persist_native_boot_record(&base.join("runtime"), record).unwrap();
    }
    let active =
        ActivationRoot::activate_with(&root, &base, &late.namespace, adopt_legacy).unwrap();
    let protected = active.protected_channels().unwrap();
    assert!(
        protected.contains(&92),
        "single custody revision did not transfer"
    );
    assert!(
        protected.contains(&91),
        "earlier custody revision hid the keyed primary"
    );
    let ticket = &late.settlement.ticket;
    let source = ticket.source.as_ref().unwrap();
    let (id, _) =
        SourceBinding::for_source(&late.namespace, 91, source, legacy_ordinal(ticket).unwrap())
            .unwrap();
    let route = active
        .source_route(&id, source.file[0], &source.session_id)
        .unwrap()
        .unwrap();
    assert_eq!(route.1.binding.channel, 91);
    let restored = Owner::adopt(queue, late.namespace.clone()).unwrap();
    let message = ticket.owning_episode.as_ref().unwrap().user_message_id;
    assert_eq!(restored.decision_held(message, ""), DecisionHeld::InFlight);
}

#[test]
fn native_9837_first_activation_with_finder_metadata_is_restartable() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let base = runtime.path().canonicalize().unwrap();
    let root = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let dir = base.join("runtime/native-settlement/claude~finder");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(".DS_Store"), b"finder").unwrap();
    let activate =
        || ActivationRoot::activate_with(&root, &base, "claude/finder", adopt_legacy).unwrap();
    drop(activate().open(91).unwrap());
    assert_eq!(activate().channels().unwrap(), [91]);
}
