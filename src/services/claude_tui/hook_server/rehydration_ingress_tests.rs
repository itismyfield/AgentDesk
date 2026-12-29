use super::*;
use crate::services::claude_tui::hook_server::observation_ingress::tests::*;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context::*, binding_events::*};

struct RegistrationRace {
    tmux: String,
    channel: u64,
    a: String,
    b: String,
    a_path: PathBuf,
    b_path: PathBuf,
    context: BindingContext,
    payload: serde_json::Value,
}

impl RegistrationRace {
    fn new(root: &std::path::Path, channel: u64) -> Self {
        let tmux = format!("native-restore-{}", uuid());
        let (a, b) = (uuid(), uuid());
        let home = root.join("claude-home");
        let cwd = root.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let transcript = |session| {
            crate::services::claude_tui::transcript_tail::claude_transcript_path(
                &cwd,
                session,
                Some(&home),
            )
            .unwrap()
        };
        let (a_path, b_path) = (transcript(&a), transcript(&b));
        std::fs::create_dir_all(a_path.parent().unwrap()).unwrap();
        std::fs::write(&a_path, format!("{{\"sessionId\":\"{a}\"}}\n")).unwrap();
        std::fs::write(&b_path, format!("{{\"sessionId\":\"{b}\"}}\n")).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: tmux.clone(),
            channel_id: Some(channel),
            owner_runtime_root: root.display().to_string(),
            host: None,
            expected_native_session_id: Some(a.clone()),
            launch_mode: "fresh".into(),
            provider_root: Some(home),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        PreparedIncarnation::create(context.clone()).unwrap();
        std::fs::write(
            session_host::session_temp_path(&tmux, "spawn_nonce"),
            &context.execution_nonce,
        )
        .unwrap();
        let payload = serde_json::json!({"session_id":b,"source":"clear","transcript_path":b_path});
        Self {
            tmux,
            channel,
            a,
            b,
            a_path,
            b_path,
            context,
            payload,
        }
    }

    fn envelope(&self) -> HookBindingEnvelope {
        HookBindingEnvelope {
            context: CapturedContext::Captured(self.context.clone().into()),
            observed: ObservedHookProcess::default(),
        }
    }

    fn restore(&self, path: &std::path::Path) {
        dedupe::register_tmux_channel(&self.tmux, self.channel);
        assert!(dedupe::register_rehydrated_tmux_runtime_binding(
            "claude",
            &self.tmux,
            self.channel,
            claude(path, &self.a),
        ));
        dedupe::register_provider_session("claude", &self.a, &self.tmux);
    }
}

#[path = "o_restart_preservation_tests.rs"]
mod o_restart;

#[test]
fn startup_before_hosted_recovery_asks_the_relay_to_retry() {
    let (root, _env) = dedupe::binding_context::tests::fixture();
    let ingress = Ingress::new();
    let race = RegistrationRace::new(root.path(), 7_559);
    ingress.hold_discovery();
    let header = race.envelope().encode().unwrap();
    let uri = format!("/hooks/claude/SessionStart?session_id={}", race.a);
    let payload =
        serde_json::json!({"session_id":race.a,"source":"startup","transcript_path":race.a_path});
    let request = uuid();
    let send = || ingress.send_envelope(&uri, &payload, Some(&request), Some(&header));
    let retry = || {
        let (status, body) = send();
        assert_eq!(status, 425);
        assert_eq!(body["reason"], "Unavailable(RestoreNotReady)");
    };
    retry();
    let kind = crate::services::hosted_launch::host_kind_temp_ext_for_test();
    let path = session_host::session_temp_path(&race.tmux, kind);
    std::fs::write(&path, session_host::HostKind::Rex.as_str()).unwrap();
    mark_boot_discovery_complete();
    retry();
    std::fs::remove_file(path).unwrap();
    assert_eq!(send().0, 202);
}

#[test]
fn hook_refresh_same_uuid_stop_retries_until_the_writer_can_apply_it() {
    use crate::services::tui_o::{
        ownership::OwnershipGate,
        shadow::{ShadowProvider, binding_reader::source_id_for, capture::renumber},
        store::{InitSource, Initialized, OStore, StoreConfig},
        writer::{
            binding::BindingLog,
            deliver::ChannelWriter,
            host::test_io::{Alarms, AnyLease, Posts},
            pieces::UnitDeriver,
            rotation::Sources,
        },
    };
    use sha2::Digest;
    let (root, _env) = dedupe::binding_context::tests::fixture();
    let ingress = Ingress::new();
    let race = RegistrationRace::new(root.path(), 7_557);
    let channel = race.channel;
    let path = race.a_path.clone();
    let restore = || race.restore(&path);
    restore();
    let payload = serde_json::json!({"session_id":race.a,"transcript_path":path});
    assert_eq!(
        ingress.claude_hook("SessionStart", &race.a, &payload, Some(&uuid())),
        202
    );
    let old = source_id_for(&race.a, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let prefix_hash = hex::encode(sha2::Sha256::digest(&bytes));
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
        .unwrap()
        .unwrap();
    let era = store
        .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                initial_binding_seq: None,
                channel,
                sources: vec![InitSource {
                    source_id: old.clone(),
                    delivery_start: bytes.len() as u64,
                    prefix_hash: prefix_hash.clone(),
                }],
                initial_anchor: 100,
                build_digest: "fixture".into(),
                at: chrono::Utc::now(),
                policy_parent: None,
            })
        })
        .unwrap();
    dedupe::reset_state_for_tests();
    backdate_fixture_pin(channel, &old);
    ingress.hold_discovery();
    let _shift = renumber::shift(&path, 1 << 40);
    let request = uuid();
    let header = race.envelope().encode().unwrap();
    let uri = format!("/hooks/claude/Stop?session_id={}", race.a);
    let send = || {
        ingress
            .send_envelope(&uri, &payload, Some(&request), Some(&header))
            .0
    };
    let seq = events(channel).len();
    assert_eq!(send(), 425);
    assert_eq!(events(channel).len(), seq);
    restore();
    assert_eq!(send(), 202);
    assert_eq!(send(), 202);
    let refreshed: Vec<_> = events(channel)
        .into_iter()
        .filter(|event| {
            event.cause == BindingCause::SameSessionVerified
                && event.evidence.hook_event.as_deref() == Some("stop")
        })
        .collect();
    assert_eq!(refreshed.len(), 1);
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    let mut writer = ChannelWriter::new(
        store.open_channel(&era, channel).unwrap().unwrap(),
        gate,
        Arc::new(Posts::default()),
        AnyLease,
        Alarms::default(),
    );
    let mut sources = Sources::new(channel, ShadowProvider::Claude, Arc::new(BindingLog));
    sources
        .resume(
            &mut writer,
            &mut UnitDeriver::new(channel, ShadowProvider::Claude),
            &mut std::collections::VecDeque::new(),
        )
        .unwrap();
    sources.follow(&mut writer).unwrap();
    let current = source_id_for(&race.a, &path).unwrap();
    assert_eq!(
        writer.store().binding_checkpoint().unwrap(),
        Some(refreshed[0].seq)
    );
    assert_eq!(
        writer.store().cursor(&current).unwrap().prefix_hash,
        prefix_hash
    );
    assert!(writer.store().cursor(&old).is_none());
}

#[test]
fn an_old_hook_cannot_rebind_the_transcript_after_the_execution_marker_changes() {
    let (root, _env) = dedupe::binding_context::tests::fixture();
    let ingress = Ingress::new();
    let race = RegistrationRace::new(root.path(), 7_558);
    race.restore(&race.a_path);
    let mut successor = race.context.clone();
    successor.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
    PreparedIncarnation::create(successor.clone()).unwrap();
    let marker = session_host::session_temp_path(&race.tmux, "spawn_nonce");
    std::fs::write(&marker, &successor.execution_nonce).unwrap();
    let before = events(race.channel);
    let header = race.envelope().encode().unwrap();
    let uri = format!("/hooks/claude/SessionStart?session_id={}", race.a);
    ingress.send_envelope(&uri, &race.payload, Some(&uuid()), Some(&header));
    assert_eq!(events(race.channel).len(), before.len());
    assert_eq!(
        dedupe::runtime_binding_for_tmux_session(&race.tmux)
            .unwrap()
            .session_id
            .as_deref(),
        Some(race.a.as_str()),
    );
    assert_eq!(
        std::fs::read_to_string(marker).unwrap(),
        successor.execution_nonce
    );
}
