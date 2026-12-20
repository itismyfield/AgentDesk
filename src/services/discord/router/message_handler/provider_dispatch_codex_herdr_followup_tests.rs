use super::*;

#[path = "provider_dispatch_codex_t14_composed_tests.rs"]
mod t14_composed;

#[path = "provider_dispatch_codex_herdr_activation_tests.rs"]
mod activation;

use crate::services::discord::krx_session_host_test_host::herdr_termination_rig::SINGLE_PANE_TERMINATION;
use crate::services::discord::{self, SharedData, commands};
use crate::services::provider::ProviderRuntimeExt;
use crate::services::session_host::herdr_socket_rig_tests::PROVIDER;
use poise::serenity_prelude::ChannelId;

pub(super) async fn settings(
    shared: &Arc<SharedData>,
) -> (
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<bool>,
    Option<u64>,
) {
    let channel = ChannelId::new(CHANNEL);
    let provider = ProviderKind::Codex;
    let launch = commands::turn_launch_settings(shared, channel, channel, None).await;
    let (model, effort) = launch.model_and_effort(&provider).await;
    let window = provider.resolve_context_window(model.as_deref());
    let limit = provider.compact_cli_config(80, window)[0]
        .1
        .parse()
        .unwrap();
    (
        model,
        effort,
        commands::channel_fast_mode_setting(shared, channel).await,
        commands::channel_codex_goals_setting(shared, channel).await,
        Some(limit),
    )
}

pub(super) fn replacement_owner(
    row: &HostedRecord,
    prompt: String,
) -> claude_tui::owner_input::LaunchGuard {
    use claude_tui::owner_input::{Lineage, install_launch};
    let HostedRecord::Known(record) = row else {
        panic!("expected a bound predecessor")
    };
    let logical = record.owner.logical_key.clone();
    let socket = &record.location.as_ref().unwrap().socket_addr;
    let mut attempt = json!({"provider":"codex","target":{"host":"herdr","root":socket,
        "owner":logical,"execution_nonce":record.execution_nonce}});
    install_launch(Box::new(move |lineage, target, source, _, submit| {
        assert_eq!(source["kind"], "pre_source");
        let admits = |attempt: &Value| {
            owner_input::admits_lineage(
                &Lineage::Existing,
                &lineage,
                attempt,
                &target,
                Some(&logical),
            )
        };
        assert!(admits(&attempt));
        attempt["target"]["execution_nonce"] = json!("another");
        assert!(!admits(&attempt));
        submit(prompt).map_err(|error| error.into_legacy())
    }))
}

fn replace(fx: &Fixture, ports: &Ports<'_>) -> Result<PathBuf, String> {
    let predecessor = fx.record();
    let request_start = fx.rig.requests().len();
    let result = replace_turn(fx, ports, None::<fn()>, None);
    if let Err(reason) = &result {
        assert_eq!(fx.record(), predecessor, "{reason}");
        assert!(
            fx.rig.requests()[request_start..]
                .iter()
                .all(|r| r["method"] != SINGLE_PANE_TERMINATION)
        );
    }
    result.map(|(path, text)| {
        assert_eq!(text, "답");
        path
    })
}

fn recall_reply(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|row| {
            row["payload"]["last_agent_message"]
                .as_str()
                .map(|message| format!("기억한 값은 {message}"))
        })
        .unwrap_or_else(|| "답".into())
}

fn replace_turn<T>(
    fx: &Fixture,
    ports: &Ports<'_>,
    on_close: Option<impl FnOnce() -> T>,
    history: Option<(&str, &Path)>,
) -> Result<(PathBuf, String), String> {
    use crate::test_support::wait::recv_within;
    let pause = on_close.is_some();
    let (closing, closed) = std::sync::mpsc::channel();
    let launcher = &ports.launcher;
    let launched = launcher.nonces.lock().unwrap().len();
    let before = fx.rig.sends().len();
    let old = launcher.nonces.lock().unwrap()[launched - 1].clone();
    let mut rollout = None;
    let rig = Arc::downgrade(&fx.rig);
    let context = context_of(&old);
    let request_start = fx.rig.requests().len();
    fx.rig.on_reply(move |call| {
        let request = json!(&call.request);
        if request["method"] == SINGLE_PANE_TERMINATION {
            assert_eq!(request["params"]["pane_id"], PANE);
            let rig = rig.upgrade().unwrap();
            rig.provider_seen(&context, false);
            rig.show_panes(&[]);
            rig.answer("pane.read", Value::Null);
            rig.answer("pane.process_info", Value::Null);
            if pause {
                let (resume, resumed) = std::sync::mpsc::channel::<()>();
                closing.send(resume).unwrap();
                recv_within(&resumed, LIMIT);
            }
        }
    });
    let predecessor = fx.record();
    let replacing =
        matches!(&predecessor, HostedRecord::Known(row) if row.state == HostedState::Bound);
    let (result, messages) = fx.drive(&predecessor, ports, replacing, || {
        let transient = on_close.map(|action| {
            let resume = recv_within(&closed, LIMIT);
            let guard = action();
            resume.send(()).unwrap();
            guard
        });
        if !wait_for(&fx.finished, "replacement", || {
            launcher.nonces.lock().unwrap().len() > launched
        }) {
            return;
        }
        drop(transient);
        let nonce = launcher.nonces.lock().unwrap()[launched].clone();
        assert_ne!(nonce, old);
        assert_eq!(fx.rig.sends().len(), before);
        let terminated = fx.rig.requests()[request_start..]
            .iter()
            .any(|r| r["method"] == SINGLE_PANE_TERMINATION);
        assert_eq!(terminated, replacing);
        fx.rig.run_provider(&context_of(&nonce), false);
        fx.rig.foreground(&[PROVIDER]);
        fx.rig.show_panes(&[PANE]);
        fx.rig.answer("pane.read", screen(READY));
        if wait_for(&fx.finished, "first prompt", || {
            fx.rig.sends().len() >= before + 2
        }) {
            let script =
                std::fs::read_to_string(session_host::session_temp_path(fx.logical(), "sh"))
                    .unwrap();
            let exec = script
                .lines()
                .find(|line| line.starts_with("exec "))
                .unwrap();
            let resumed = history.filter(|(id, _)| {
                exec.split_once("'resume'")
                    .is_some_and(|(_, args)| args.contains(&format!("'{id}'")))
            });
            let (id, path, source) = match resumed {
                Some((id, path)) => (id.to_owned(), path.to_owned(), "resume"),
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let path = fx.rollout(&id);
                    (id, path, "startup")
                }
            };
            assert_eq!(
                fx.session_hook(&context_of(&nonce), &id, &path, source),
                202
            );
            let reply = recall_reply(&path);
            append(&path, &turn_lines("replacement", &reply));
            rollout = Some(path);
        }
    });
    fx.rig.on_reply(|_| {});
    if let Err(reason) = result {
        assert_eq!(fx.rig.sends().len(), before, "{reason}");
        assert!(texts(&messages).is_empty(), "{reason}");
        return Err(reason);
    }
    assert_eq!(texts(&messages).len(), 1);
    assert_eq!(fx.rig.sends()[before..], prompt_sends());
    assert_eq!(fx.row(), Some(HostedState::Bound));
    Ok((rollout.unwrap(), texts(&messages)[0].to_string()))
}

fn reuse(fx: &Fixture, ports: &Ports<'_>, path: &Path, turn: &str) {
    let bound = fx.record();
    let before = fx.rig.sends().len();
    let (next, messages) = fx.turn(&bound, ports, || reply(fx, path, before + 2, turn, "후속"));
    assert_eq!(next, Ok(()));
    assert_eq!(texts(&messages), ["후속"]);
    assert_eq!(fx.rig.sends()[before..], prompt_sends());
    assert_eq!(fx.record(), bound);
}

fn assert_launch(fx: &Fixture, model: &str, effort: &str) {
    let HostedRecord::Known(bound) = fx.record() else {
        panic!("expected a bound execution");
    };
    let files =
        crate::services::codex_tui::session::CodexTuiSessionFiles::for_tmux_session(fx.logical());
    let snapshot: Value =
        serde_json::from_slice(&std::fs::read(files.launch_options_snapshot_path).unwrap())
            .unwrap();
    let stored = std::fs::read_to_string(files.launch_options_fingerprint_path).unwrap();
    let (nonce, fingerprint) = stored.split_once(' ').unwrap();
    assert_eq!(nonce, bound.execution_nonce.as_str());
    assert_eq!(snapshot["fingerprint"], fingerprint);
    assert_eq!(snapshot["fields"]["model"], json!([model]));
    assert_eq!(snapshot["fields"]["reasoning_effort"], json!([effort]));
    for key in ["prompt", "developer_instructions", "resume_session_id"] {
        assert!(snapshot["fields"].get(key).is_none());
    }
    let script =
        std::fs::read_to_string(session_host::session_temp_path(fx.logical(), "sh")).unwrap();
    let exec = script
        .lines()
        .find(|line| line.starts_with("exec "))
        .unwrap();
    assert!(exec.contains(&format!("'-m' '{model}'")));
    assert!(exec.contains(&format!("'model_reasoning_effort={effort:?}'")));
}

fn blocked(fx: &Fixture, ports: &Ports<'_>, observed: &HostedRecord, why: &str, closes: usize) {
    let bound = fx.record();
    let sends = fx.rig.sends();
    let start = fx.rig.requests().len();
    let launched = ports.launcher.nonces.lock().unwrap().len();
    let (result, _) = fx.drive(observed, ports, true, || {});
    let error = result.unwrap_err();
    assert!(error.contains(why), "{error}");
    assert_eq!(fx.record(), bound);
    assert_eq!(fx.rig.sends(), sends);
    assert_eq!(ports.launcher.creates.load(Ordering::SeqCst), launched);
    assert_eq!(ports.launcher.nonces.lock().unwrap().len(), launched);
    assert_eq!(
        fx.rig.requests()[start..]
            .iter()
            .filter(|r| r["method"] == SINGLE_PANE_TERMINATION)
            .count(),
        closes
    );
}

fn before_replacement(fx: &Fixture, ports: &mut Ports<'_>) {
    use crate::services::herdr_launch::clear_epoch::{
        begin_clear,
        test_support::{Point, watch},
    };
    let bound = fx.record();
    let mut stale = bound.clone();
    let HostedRecord::Known(record) = &mut stale else {
        panic!("expected Bound")
    };
    record.source_ref.initial_source = Some("stale-source".into());
    blocked(fx, ports, &stale, "bound execution changed", 0);
    ports.endpoint.config_key = "different".into();
    blocked(fx, ports, &bound, "endpoint changed", 0);
    ports.endpoint.config_key = KEY.into();
    let _watch = watch(&fx.owner, Point::Checked, || {
        drop(begin_clear("codex", TOKEN, CHANNEL));
    });
    blocked(fx, ports, &bound, "clear changed the launch epoch", 0);
}

#[test]
fn a_compact_staged_after_the_readiness_wait_keeps_the_followup_unwritten_pg() {
    let fx = Fixture::admitted("compact-race");
    let launcher = Arc::new(Launcher::default());
    let (first, _) = fx.turn(&HostedRecord::Legacy, &fx.ports(&launcher), || {
        let nonce = fx.start_provider(&launcher, true).unwrap();
        fx.answer(&nonce).unwrap();
    });
    assert_eq!(first, Ok(()));
    let sends = fx.rig.sends();
    let staged = READY.replace("\n›\n", "\n› /compact\n");
    fx.rig
        .answer_sequence("pane.read", [screen(READY), screen(&staged)]);
    let (next, _) = fx.turn(&fx.record(), &fx.ports(&launcher), || {});
    assert!(next.unwrap_err().contains("ComposerDraft"));
    assert_eq!(fx.rig.sends(), sends);
}

#[test]
fn model_selection_replaces_bound_once_and_delivers_both_inputs_pg() {
    let results = [None, Some(false), Some(true)].map(|terminate| {
        let result = model_selection(terminate);
        eprintln!("herdr_terminate_enabled={terminate:?} replacement={result:?}");
        result
    });
    assert_eq!(results, [Ok(()), Ok(()), Ok(())]);
}

fn replacement_shared(fx: &Fixture, name: &str) -> Arc<SharedData> {
    let mut shared = discord::make_shared_data_for_tests();
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = ProviderKind::Codex;
    data.token_hash = TOKEN.into();
    fx.rt.block_on(discord::host_defer_gate::tests::map_channel(
        &shared,
        ChannelId::new(CHANNEL),
        name,
    ));
    shared
}

fn with_writer(tag: &str) -> (Fixture, ODrive) {
    with_parent_writer(tag, None)
}

fn with_parent_writer(tag: &str, parent: Option<u64>) -> (Fixture, ODrive) {
    let mut fx = Fixture::with_parent(tag, crate::config::TestRuntimeRootGuard::new(), parent);
    let writer = ODrive::new();
    fx._guards.push(Guard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        writer.root(),
    ));
    (fx, writer)
}

fn original_turn(fx: &Fixture, ports: &Ports<'_>) -> (String, PathBuf) {
    let mut original = None;
    fx.rig.show_panes(&[PANE]);
    let (first, messages) = fx.turn(&HostedRecord::Legacy, ports, || {
        if let Some(nonce) = fx.start_provider(&ports.launcher, true) {
            original = fx.answer(&nonce);
        }
    });
    assert_eq!(first, Ok(()));
    assert_eq!(texts(&messages), ["답"]);
    original.unwrap()
}

fn select_model(fx: &Fixture, shared: &Arc<SharedData>, model: &str) {
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let _hosts = crate::config::session_hosts::force_for_test(Some(&local), &[(CHANNEL, &local)]);
    let channel = ChannelId::new(CHANNEL);
    assert!(
        fx.rt
            .block_on(commands::update_channel_model_override(
                shared,
                "test-token",
                channel,
                &ProviderKind::Codex,
                Some(model.into()),
            ))
            .unwrap()
    );
    assert!(!shared.overrides.session_reset_pending.contains(&channel));
}

fn model_selection(terminate: Option<bool>) -> Result<(), String> {
    let (fx, mut writer) = with_writer("model-change");
    let (_config, _home, _live) = fx.model_selection_env(terminate);
    let _effort = fx.reasoning_effort("medium");
    let cache = fx.home.join(".codex/models_cache.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let cache_window = |tokens: u64| {
        let models = json!({"models":[{"slug":"gpt-6-sol","context_window":tokens}]});
        std::fs::write(&cache, models.to_string()).unwrap();
    };
    cache_window(272000);
    let shared = replacement_shared(&fx, "model-change");
    let select = |model: &str| select_model(&fx, &shared, model);
    let launcher = Arc::new(Launcher::default());
    let mut ports = fx.ports(&launcher);
    ports.boot.shared = Some(&shared);
    select("gpt-6-luna");
    let (id, path) = original_turn(&fx, &ports);
    assert_launch(&fx, "gpt-6-luna", "medium");
    reuse(&fx, &ports, &path, "t2");
    reuse(&fx, &ports, &path, "t3");
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    assert!(
        fx.rig
            .requests()
            .iter()
            .all(|call| call["method"] != SINGLE_PANE_TERMINATION)
    );
    let files =
        crate::services::codex_tui::session::CodexTuiSessionFiles::for_tmux_session(fx.logical());
    let fingerprint = files.launch_options_fingerprint_path;
    let prior = std::fs::read(&fingerprint).unwrap();
    let snapshot = std::fs::read(&files.launch_options_snapshot_path).unwrap();
    if terminate.is_none() {
        let mut untrusted: Value = serde_json::from_slice(&snapshot).unwrap();
        untrusted["fields"]["developer_instructions"] = json!(["not for logs"]);
        std::fs::write(&files.launch_options_snapshot_path, untrusted.to_string()).unwrap();
    }
    fx.rt.block_on(writer.step());
    select("gpt-6-sol");
    if terminate == Some(false) {
        before_replacement(&fx, &mut ports);
    }
    if terminate == Some(true) {
        let _restore = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut live = (*crate::config_live_reload::current().unwrap()).clone();
        live.runtime.herdr_codex_turn_enabled = Some(false);
        crate::config_live_reload::install(live);
        blocked(&fx, &ports, &fx.record(), "Disabled", 0);
    }
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let _capture = tracing::subscriber::set_default(subscriber);
    let (path, text) = replace_turn(
        &fx,
        &ports,
        Some(|| fx.reasoning_effort("low")),
        Some((&id, &path)),
    )?;
    assert_eq!(text, "기억한 값은 후속");
    assert_launch(&fx, "gpt-6-sol", "medium");
    reuse(&fx, &ports, &path, "t4");
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 2);
    assert_eq!(launcher.nonces.lock().unwrap().len(), 2);
    assert_eq!(
        fx.rig
            .requests()
            .iter()
            .filter(|r| r["method"] == SINGLE_PANE_TERMINATION)
            .count(),
        1
    );
    cache_window(340000);
    fx.rig.answer("pane.read", Value::Null);
    replace(&fx, &ports)?;
    let _next_effort = fx.reasoning_effort("high");
    fx.rig.answer(
        "pane.read",
        screen(
            "
› unsent draft
gpt-5.4 xhigh · /tmp",
        ),
    );
    replace(&fx, &ports)?;
    assert_launch(&fx, "gpt-6-sol", "high");
    if terminate.is_none() {
        std::fs::write(&files.launch_options_snapshot_path, snapshot).unwrap();
        cache_window(350000);
        replace(&fx, &ports)?;
    }
    std::fs::write(&fingerprint, prior).unwrap();
    blocked(&fx, &ports, &fx.record(), "LaunchOptionsChanged", 0);
    std::fs::rename(&fingerprint, fingerprint.with_extension("absent")).unwrap();
    let recover = || match terminate {
        Some(true) => replace(&fx, &ports).map(drop),
        _ => {
            assert_eq!(replace(&fx, &ports).unwrap_err(), "Disabled");
            Ok(())
        }
    };
    recover()?;
    std::fs::write(&fingerprint, [0xff]).unwrap();
    recover()?;
    let logs = std::fs::read_to_string(log.path()).unwrap();
    assert!(!logs.contains("not for logs"));
    let changes: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("launch_options_mismatch"))
        .collect();
    let recovery = if terminate.is_none() {
        assert!(changes[3].contains("snapshot describes another fingerprint"));
        assert!(changes[3].contains("unknown"));
        assert!(!changes[3].contains("model:"));
        4
    } else {
        3
    };
    assert_eq!(changes.len(), recovery + 3);
    assert!(changes[2].contains("reasoning_effort: medium -> high"));
    assert!(changes[recovery].contains("foreign"));
    assert!(changes[recovery + 1].contains("missing"));
    assert!(changes[recovery + 2].contains("unreadable"));
    assert!(changes[0].contains("model: gpt-6-luna -> gpt-6-sol"));
    assert!(changes[1].contains("compact_token_limit: 217600 -> 272000"));
    assert!(!changes[1].contains("model:"));
    if terminate == Some(true) {
        fx.rt.block_on(writer.step());
        select("gpt-6-luna");
        blocked(&fx, &ports, &fx.record(), "Indeterminate", 1);
    }
    Ok(())
}

pub(super) fn child_scope(parent: u64, rig: &HerdrRig) -> impl Sized + 'static {
    use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
    use session_host::surface_policy::{Relation, force_relation_for_test};
    let config = serde_json::from_value(json!({
        "server": {}, "cluster": {"instance_id": NODE},
        "agents": [{"id":"strategy", "name":"Strategy", "channels": {
            "codex": {"id": parent.to_string(), "runtime":"tui"}}}],
        "session_hosts": {"herdr": {
            "endpoints": {(KEY): {"execution_node": NODE, "socket_path": rig.socket(),
                "herdr_home":"/adk/herdr", "herdr_session": SESSION}},
            "channels": {(parent.to_string()): KEY}}}
    }))
    .unwrap();
    (
        crate::config::session_hosts::force_config_for_test(&config),
        force_relation_for_test(CHANNEL, Relation::Child { parent }),
        crate::services::tui_o::cutover::test_override::force_channels(&[(CHANNEL, CodexTui)]),
        crate::services::herdr_launch::force_writer_accepts(Some(true)),
    )
}

fn retire_exited(fx: &Fixture) {
    use discord::herdr_terminate::{ExecutionEnd, execution_end, load, retire_confirmed};

    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    fx.rt.block_on(async {
        let key = format!("codex/{TOKEN}/{NODE}:{}", fx.logical());
        let row = load(&fx.pool, &key).await.unwrap();
        let HostedRecord::Known(record) = &row.record else {
            panic!("missing execution")
        };
        let target = session_host::herdr_endpoints().target(record).unwrap();
        assert_eq!(
            execution_end(target, record.clone()).await,
            ExecutionEnd::Ended
        );
        retire_confirmed(&fx.pool, &row, record).await.unwrap();
    });
}

fn enable_goals(fx: &Fixture, shared: &SharedData) {
    fx.rt
        .block_on(shared.settings.write())
        .channel_codex_goals
        .insert(CHANNEL.to_string(), true);
}

fn expect_fresh(fx: &Fixture, ports: &Ports<'_>, id: &str, path: &Path) -> PathBuf {
    let (new_path, text) = replace_turn(fx, ports, None::<fn()>, Some((id, path))).unwrap();
    let script =
        std::fs::read_to_string(session_host::session_temp_path(fx.logical(), "sh")).unwrap();
    let exec = script
        .lines()
        .find(|line| line.starts_with("exec "))
        .unwrap();
    assert!(!exec.contains("'resume'"), "unexpected resume of {id}");
    assert_ne!(new_path, path);
    assert_eq!(text, "답");
    new_path
}

#[test]
fn codex_bound_child_replaces_changed_options_in_parent_workspace_pg() {
    after_child_close_refusal(false);
}

#[test]
fn rejected_model_change_cannot_resume_a_child_after_an_ordinary_exit_pg() {
    after_child_close_refusal(true);
}

#[test]
fn a_confirmed_survivor_does_not_resume_after_its_later_exit_pg() {
    let (fx, mut writer) = with_writer("survivor");
    let (_config, _home, _live) = fx.model_selection_env(Some(true));
    let shared = replacement_shared(&fx, "survivor");
    let launcher = Arc::new(Launcher::default());
    let mut ports = fx.ports(&launcher);
    ports.boot.shared = Some(&shared);
    let (id, path) = original_turn(&fx, &ports);
    fx.rt.block_on(writer.step());
    select_model(&fx, &shared, "gpt-6-sol");
    let bound = fx.record();
    let HostedRecord::Known(record) = &bound else {
        panic!("missing bound pane")
    };
    let (result, messages) = fx.drive(&bound, &ports, true, || {});
    assert!(result.is_err());
    assert!(texts(&messages).is_empty());
    fx.rig
        .provider_seen(&context_of(&record.execution_nonce), false);
    fx.rig.show_panes(&[]);
    retire_exited(&fx);
    expect_fresh(&fx, &ports, &id, &path);
}

fn refuse_queue_write(fx: &Fixture, shared: &SharedData) {
    fx.rt.block_on(async {
        shared
            .mailbox(ChannelId::new(CHANNEL))
            .v2_request(|slot| {
                slot.as_mut().unwrap().cancel_fault_for_tests(true);
                Ok(())
            })
            .await
            .unwrap();
    });
}

#[test]
fn restored_idle_resume_cannot_override_a_goals_change_pg() {
    let (fx, mut writer) = with_writer("goals");
    let (_config, _home, _live) = fx.model_selection_env(Some(true));
    let launcher = Arc::new(Launcher::default());
    let (id, path) = {
        let shared = replacement_shared(&fx, "goals");
        let mut ports = fx.ports(&launcher);
        ports.boot.shared = Some(&shared);
        let (id, path) = original_turn(&fx, &ports);
        fx.rt.block_on(writer.step());
        let HostedRecord::Known(record) = fx.record() else {
            panic!("missing bound pane")
        };
        let _runtime = fx.rt.enter();
        ports.save_settings_resume(&record, id.clone()).unwrap();
        enable_goals(&fx, &shared);
        refuse_queue_write(&fx, &shared);
        assert!(replace(&fx, &ports).is_err());
        (id, path)
    };
    let restored = replacement_shared(&fx, "goals");
    let mut ports = fx.ports(&launcher);
    ports.boot.shared = Some(&restored);
    enable_goals(&fx, &restored);
    expect_fresh(&fx, &ports, &id, &path);
}

#[test]
fn goals_change_preserves_a_required_continuation_and_leaves_older_resumes_alone_pg() {
    for required in [true, false] {
        let (fx, mut writer) = with_writer("continuation");
        let (_config, _home, _live) = fx.model_selection_env(Some(true));
        let shared = replacement_shared(&fx, "continuation");
        let launcher = Arc::new(Launcher::default());
        let mut ports = fx.ports(&launcher);
        ports.boot.shared = Some(&shared);
        let (id, path) = original_turn(&fx, &ports);
        fx.rt.block_on(writer.step());
        if required {
            let HostedRecord::Known(record) = fx.record() else {
                panic!("missing bound pane")
            };
            let channel = ChannelId::new(CHANNEL);
            let persistence = shared.queue_persistence_context(&shared.provider, channel);
            fx.rt.block_on(async {
                shared
                    .mailbox(channel)
                    .v2_ensure_channel(&persistence, channel)
                    .await
                    .unwrap();
                commands::effort_restart::intent::record_herdr(
                    &shared,
                    channel,
                    &record,
                    id.clone(),
                    Some(uuid::Uuid::new_v4().to_string()),
                )
                .await
                .unwrap();
            });
            enable_goals(&fx, &shared);
            refuse_queue_write(&fx, &shared);
        } else {
            select_model(&fx, &shared, "gpt-6-sol");
        }
        let (_, text) = replace_turn(&fx, &ports, None::<fn()>, Some((&id, &path))).unwrap();
        assert_eq!(text, "기억한 값은 답");
        if !required {
            enable_goals(&fx, &shared);
            refuse_queue_write(&fx, &shared);
            expect_fresh(&fx, &ports, &id, &path);
        }
    }
}

#[test]
fn clear_after_retirement_cancels_the_unlaunched_settings_resume_pg() {
    let (fx, mut writer) = with_writer("clear");
    let (_config, _home, _live) = fx.model_selection_env(Some(true));
    let shared = replacement_shared(&fx, "clear");
    let launcher = Arc::new(Launcher::default());
    let mut ports = fx.ports(&launcher);
    ports.boot.shared = Some(&shared);
    let (id, path) = original_turn(&fx, &ports);
    fx.rt.block_on(writer.step());
    select_model(&fx, &shared, "gpt-6-sol");
    let shutdown = || {
        append(
            &path,
            &[json!({"type":"event_msg","payload":{"type":"shutdown"}})],
        )
    };
    replace_turn(&fx, &ports, Some(shutdown), Some((&id, &path))).expect_err("unread tail");
    fx.rt.block_on(writer.step());
    fx.rt.block_on(discord::mailbox_clear_channel(
        &shared,
        &shared.provider,
        ChannelId::new(CHANNEL),
    ));
    expect_fresh(&fx, &ports, &id, &path);
}

fn after_child_close_refusal(revert: bool) {
    use crate::db::dispatched_sessions::hosted_execution::test_support;
    use session_host::{HostPresence, HostSessionRef, test_support::InjectedPresenceGuard};
    let parent = 8118570;
    let (mut fx, mut writer) = with_parent_writer("child-options", Some(parent));
    fx.owner.runtime_root = writer.root().display().to_string();
    let (_config, _home, _live) = fx.model_selection_env(Some(true));
    let _presence =
        InjectedPresenceGuard::set(HostSessionRef::tmux(fx.logical()), HostPresence::Missing);
    let owner = HostedOwner {
        channel_id: parent.to_string(),
        logical_key: "AgentDesk-codex-parent".into(),
        ..fx.owner.clone()
    };
    let mut bound = test_support::record(&owner, &format!("{parent:032x}"), HostedState::Bound);
    bound.expected.as_mut().unwrap().binding_provider = "codex".into();
    let location = bound.location.as_mut().unwrap();
    location.execution_node = NODE.into();
    location.endpoint_config_key = KEY.into();
    location.socket_addr = fx.rig.socket().display().to_string();
    location.named_session = SESSION.into();
    location.pane_id = "parent-pane".into();
    fx.rt.block_on(sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,hosted_execution) VALUES ($1,'codex','idle','discord_channel',$2,$3,$4)")
        .bind(format!("codex/{TOKEN}/{NODE}:{}", owner.logical_key)).bind(TOKEN)
        .bind(parent.to_string()).bind(test_support::wire(&bound)).execute(&fx.pool)).unwrap();
    let launcher = Arc::new(Launcher {
        parent: Some(parent),
        ..Default::default()
    });
    let shared = replacement_shared(&fx, "child-options");
    let mut ports = fx.ports(&launcher);
    ports.boot.shared = Some(&shared);
    let _effort = fx.reasoning_effort("medium");
    select_model(&fx, &shared, "gpt-6-luna");
    let (id, path) = original_turn(&fx, &ports);
    fx.rt.block_on(writer.step());
    select_model(&fx, &shared, "gpt-6-sol");
    let predecessor = fx.record();
    let HostedRecord::Known(child) = &predecessor else {
        panic!("missing bound child")
    };
    let marker =
        crate::services::herdr_launch::workspace_marker(fx.logical(), &child.execution_nonce);
    let show_workspace = |with_parent: bool| {
        let mut tabs =
            vec![json!({"workspace_id":"w1","tab_id":"w1:1","label":marker,"pane_count":1})];
        let pane = |id: &str, tab: &str| {
            json!({"pane_id":id,"terminal_id":id,"workspace_id":"w1",
            "tab_id":tab,"focused":false,"agent_status":"idle","revision":7})
        };
        let mut panes = vec![pane(PANE, "w1:1")];
        if with_parent {
            tabs.push(json!({"workspace_id":"w1","tab_id":"w1:2","label":"1","pane_count":1}));
            panes.push(pane("parent-pane", "w1:2"));
        }
        fx.rig.answer("session.snapshot", json!({"type":"session_snapshot","snapshot":{
            "version":"0.9.3","protocol":22,"workspaces":[{"workspace_id":"w1","label":"parent",
            "pane_count":panes.len(),"tab_count":tabs.len()}],"tabs":tabs,"panes":panes,"layouts":[],"agents":[]
        }}));
    };
    let close_targets = || {
        fx.rig.requests().into_iter().filter(|request| {
            request["method"]
                .as_str()
                .is_some_and(|method| method.ends_with(".close"))
        })
    };
    show_workspace(false);
    assert!(replace(&fx, &ports).is_err());
    assert_eq!(fx.record(), predecessor);
    assert!(close_targets().next().is_none());
    show_workspace(true);
    if revert {
        select_model(&fx, &shared, "gpt-6-luna");
        reuse(&fx, &ports, &path, "after-revert");
        fx.rt.block_on(writer.step());
        fx.rig
            .provider_seen(&context_of(&child.execution_nonce), false);
        fx.rig.show_panes(&["parent-pane"]);
        retire_exited(&fx);
    } else {
        enable_goals(&fx, &shared);
    }
    let path = expect_fresh(&fx, &ports, &id, &path);
    reuse(&fx, &ports, &path, "child-followup");
    assert!(
        close_targets().all(|request| request["method"] == SINGLE_PANE_TERMINATION
            && request["params"]["pane_id"] == PANE)
    );
}

fn compact_and_recall(fx: &Fixture, ports: &Ports<'_>, path: &Path) -> Result<String, String> {
    use crate::services::claude_tui::input::compact::Outcome;
    use crate::services::codex_tui::input::compact;

    let bound = fx.record();
    let HostedRecord::Known(record) = &bound else {
        panic!("expected a bound pane")
    };
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let target = session_host::herdr_endpoints().target(record).unwrap();
    let ansi = |text| {
        let mut view = screen(text);
        view["read"]["format"] = json!("ansi");
        view
    };
    let staged = "› /compact        summarize conversation to prevent hitting the context limit\n\n› /compact\n\n  gpt-5.4 · Fast off · Context 100% left";
    fx.rig.answer_sequence(
        "pane.read",
        [
            ansi("› \n\n  gpt-5.4 · Fast off · Context 100% left"),
            ansi(staged),
            screen(READY),
        ],
    );
    assert_eq!(
        compact::send(&target, fx.logical(), &|| fx.record() == bound),
        Outcome::Sent
    );
    append(path, &[json!({"type":"compacted","payload":{}})]);
    let before = fx.rig.sends().len();
    let (result, messages) = fx.turn(&fx.record(), ports, || {
        reply(fx, path, before + 2, "after-compact", &recall_reply(path))
    });
    result?;
    assert_eq!(texts(&messages).len(), 1);
    Ok(texts(&messages)[0].to_owned())
}

#[derive(Clone, Copy)]
enum OnClose {
    Flush,
    Lag,
    RefuseCreate,
    Unreadable,
    ConcurrentRetirement,
}

fn recall_after(command: &str, event: Option<OnClose>) -> Result<bool, String> {
    let (fx, mut writer) = with_writer(command);
    let (_config, _home, _live) = fx.model_selection_env(Some(true));
    let shared = replacement_shared(&fx, command);
    let launcher = Arc::new(Launcher::default());
    let mut ports = fx.ports(&launcher);
    ports.boot.shared = Some(&shared);
    let id = uuid::Uuid::new_v4().to_string();
    let word = uuid::Uuid::new_v4().to_string();
    let path = fx.rollout(&id);
    fx.rig.show_panes(&[PANE]);
    let (first, messages) = fx.turn(&HostedRecord::Legacy, &ports, || {
        let nonce = fx.start_provider(&launcher, true).unwrap();
        assert!(wait_for(&fx.finished, "first prompt", || fx
            .rig
            .sends()
            .len()
            == 2));
        assert_eq!(fx.session_start(&context_of(&nonce), &id, &path), 202);
        append(&path, &turn_lines("original", &word));
    });
    assert_eq!(first, Ok(()));
    assert_eq!(texts(&messages), [word.as_str()]);
    let response = if command == "compact" {
        fx.rt.block_on(writer.step());
        compact_and_recall(&fx, &ports, &path)?
    } else {
        let channel = ChannelId::new(CHANNEL);
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(CHANNEL, &local)]);
        let provider = ProviderKind::Codex;
        let changed = if command == "model" {
            fx.rt.block_on(commands::update_channel_model_override(
                &shared,
                "test-token",
                channel,
                &provider,
                Some("gpt-6-sol".into()),
            ))
        } else {
            fx.rt
                .block_on(commands::fast_save_notice(
                    &shared,
                    "test-token",
                    channel,
                    &provider,
                    async { channel },
                ))
                .map(|notice| !notice.contains("맥락 소실"))
        };
        assert!(changed.unwrap());
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
        blocked(&fx, &ports, &fx.record(), "live cursor", 0);
        fx.rt.block_on(writer.step());
        let history = Some((id.as_str(), path.as_path()));
        let during_close = || {
            if matches!(event, Some(OnClose::ConcurrentRetirement)) {
                retire_exited(&fx);
            } else if matches!(event, Some(OnClose::Unreadable)) {
                fx.rig.answer("session.snapshot", Value::Null);
            } else if matches!(event, Some(OnClose::RefuseCreate)) {
                launcher.unsent.store(true, Ordering::SeqCst);
            } else {
                append(
                    &path,
                    &[json!({"type":"event_msg","payload":{"type":"shutdown"}})],
                );
                if matches!(event, Some(OnClose::Flush)) {
                    fx.rt.block_on(writer.step());
                }
            }
        };
        let first = replace_turn(&fx, &ports, event.map(|_| during_close), history);
        let retry = || replace_turn(&fx, &ports, None::<fn()>, history);
        match event {
            Some(OnClose::ConcurrentRetirement) => {
                first.expect_err("a competing retirement won the CAS");
                retry()?.1
            }
            Some(OnClose::Unreadable) => {
                first.expect_err("the close could not be verified");
                fx.rig.show_panes(&[]);
                retire_exited(&fx);
                retry()?.1
            }
            Some(OnClose::Lag) => {
                let reason = first.unwrap_err();
                assert!(reason.contains("O cursor"), "{reason}");
                if retry().is_ok() {
                    return Err("sent before the shutdown event was captured".into());
                }
                fx.rt.block_on(writer.step());
                retry()?.1
            }
            Some(OnClose::RefuseCreate) => {
                let reason = first.unwrap_err();
                assert!(reason.contains("connect refused"), "{reason}");
                retry()?.1
            }
            _ => first?.1,
        }
    };
    let expected = format!("기억한 값은 {word}");
    let posts = fx.rt.block_on(writer.step());
    let answers: Vec<_> = posts.iter().filter(|text| text.contains(&word)).collect();
    if answers != [&word, &expected] {
        return Err(format!(
            "{command} expected the original and recalled replies for {word}, got {answers:?} and response {response}"
        ));
    }
    Ok(response == expected)
}

#[test]
fn codex_model_and_fast_recall_the_previous_turn_pg() {
    let results = ["model", "fast"].map(|command| recall_after(command, None));
    assert_eq!(results, [Ok(true), Ok(true)]);
}

#[test]
fn codex_settings_preserve_recall_across_shutdown_and_create_failure_pg() {
    let results = [
        ("model", OnClose::Flush),
        ("fast", OnClose::Lag),
        ("model", OnClose::RefuseCreate),
        ("model", OnClose::Unreadable),
        ("model", OnClose::ConcurrentRetirement),
    ]
    .map(|(command, event)| recall_after(command, Some(event)));
    assert_eq!(results, [Ok(true), Ok(true), Ok(true), Ok(true), Ok(true)]);
}

#[test]
fn codex_compact_recalls_the_previous_turn_pg() {
    assert_eq!(recall_after("compact", None), Ok(true));
}
