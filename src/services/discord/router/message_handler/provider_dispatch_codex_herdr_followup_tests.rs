use super::*;

#[path = "provider_dispatch_codex_t14_composed_tests.rs"]
mod t14_composed;

#[path = "provider_dispatch_codex_herdr_activation_tests.rs"]
mod activation;

use crate::services::discord::krx_session_host_test_host::herdr_termination_rig::SINGLE_PANE_TERMINATION;
use crate::services::discord::{self, SharedData, commands};
use crate::services::provider::ProviderRuntimeExt;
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
    let model = commands::resolve_model_for_turn(shared, channel, &provider).await;
    let window = provider.resolve_context_window(model.as_deref());
    let limit = provider.compact_cli_config(80, window)[0]
        .1
        .parse()
        .unwrap();
    (
        model,
        commands::channel_effort_level(shared, &provider, channel).await,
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
        }
    });
    let predecessor = fx.record();
    let (result, messages) = fx.drive(&predecessor, ports, true, || {
        if !wait_for(&fx.finished, "replacement", || {
            launcher.nonces.lock().unwrap().len() > launched
        }) {
            return;
        }
        let nonce = launcher.nonces.lock().unwrap()[launched].clone();
        assert_ne!(nonce, old);
        assert_eq!(fx.rig.sends().len(), before);
        let requests = fx.rig.requests();
        let previous = &requests[request_start..];
        let closes: Vec<_> = previous
            .iter()
            .enumerate()
            .filter(|(_, r)| r["method"] == SINGLE_PANE_TERMINATION)
            .collect();
        assert_eq!(closes.len(), 1);
        assert!(
            previous[..closes[0].0]
                .iter()
                .all(|r| r["method"] != "pane.read")
        );

        fx.rig.run_provider(&context_of(&nonce), false);
        fx.rig.show_panes(&[PANE]);
        fx.rig.answer("pane.read", screen(READY));
        if wait_for(&fx.finished, "first prompt", || {
            fx.rig.sends().len() >= before + 2
        }) {
            let id = uuid::Uuid::new_v4().to_string();
            let path = fx.rollout(&id);
            assert_eq!(fx.session_start(&context_of(&nonce), &id, &path), 202);
            append(&path, &answer_lines());
            rollout = Some(path);
        }
    });
    fx.rig.on_reply(|_| {});
    if let Err(reason) = result {
        assert_eq!(fx.record(), predecessor);
        assert_eq!(fx.rig.sends().len(), before);
        assert_eq!(launcher.creates.load(Ordering::SeqCst), launched);
        assert_eq!(launcher.nonces.lock().unwrap().len(), launched);
        assert!(
            fx.rig.requests()[request_start..]
                .iter()
                .all(|r| r["method"] != SINGLE_PANE_TERMINATION)
        );
        return Err(reason);
    }
    assert_eq!(texts(&messages), ["답"]);
    assert_eq!(fx.rig.sends()[before..], prompt_sends());
    assert_eq!(fx.row(), Some(HostedState::Bound));
    Ok(rollout.unwrap())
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

fn model_selection(terminate: Option<bool>) -> Result<(), String> {
    let fx = Fixture::admitted("model-change");
    let (_config, _home, _live) = fx.model_selection_env(terminate);
    let _effort = fx.reasoning_effort("medium");
    let cache = fx.home.join(".codex/models_cache.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let cache_window = |tokens: u64| {
        let models = json!({"models":[{"slug":"gpt-6-sol","context_window":tokens}]});
        std::fs::write(&cache, models.to_string()).unwrap();
    };
    cache_window(272000);
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let channel = ChannelId::new(CHANNEL);
    let mut shared = discord::make_shared_data_for_tests();
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = ProviderKind::Codex;
    data.token_hash = TOKEN.into();
    fx.rt.block_on(discord::host_defer_gate::tests::map_channel(
        &shared,
        channel,
        "model-change",
    ));
    let select = |model: &str| {
        let _hosts =
            crate::config::session_hosts::force_for_test(Some(&local), &[(CHANNEL, &local)]);
        assert!(
            fx.rt
                .block_on(commands::update_channel_model_override(
                    &shared,
                    "test-token",
                    channel,
                    &ProviderKind::Codex,
                    Some(model.into()),
                ))
                .unwrap()
        );
        assert!(!shared.overrides.session_reset_pending.contains(&channel));
    };
    let launcher = Arc::new(Launcher::default());
    let mut ports = fx.ports(&launcher);
    ports.boot.shared = Some(&shared);
    select("gpt-6-luna");
    fx.rig.show_panes(&[PANE]);
    let (first, _) = fx.turn(&HostedRecord::Legacy, &ports, || {
        if let Some(nonce) = fx.start_provider(&launcher, true) {
            let _ = fx.answer(&nonce);
        }
    });
    assert_eq!(first, Ok(()));
    select("gpt-6-sol");
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let _capture = tracing::subscriber::set_default(subscriber);
    let path = replace(&fx, &ports)?;
    let script =
        std::fs::read_to_string(session_host::session_temp_path(fx.logical(), "sh")).unwrap();
    assert!(
        script
            .lines()
            .any(|line| line.starts_with("exec ") && line.contains("gpt-6-sol"))
    );
    let replaced = fx.record();
    let (next, messages) = fx.turn(&replaced, &ports, || reply(&fx, &path, 6, "t2", "후속"));
    assert_eq!(next, Ok(()));
    assert_eq!(texts(&messages), ["후속"]);
    assert_eq!(fx.rig.sends()[4..], prompt_sends());
    assert_eq!(launcher.creates.load(Ordering::SeqCst), 2);
    assert_eq!(launcher.nonces.lock().unwrap().len(), 2);
    assert_eq!(fx.record(), replaced);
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
    let files =
        crate::services::codex_tui::session::CodexTuiSessionFiles::for_tmux_session(fx.logical());
    let fingerprint = files.launch_options_fingerprint_path;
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
    let changes: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("launch_options_mismatch"))
        .collect();
    assert_eq!(changes.len(), 5);
    assert!(changes[2].contains("reasoning_effort: medium -> high"));
    assert!(changes[3].contains("missing"));
    assert!(changes[4].contains("unreadable"));
    assert!(changes[0].contains("model: gpt-6-luna -> gpt-6-sol"));
    assert!(changes[1].contains("compact_token_limit: 217600 -> 272000"));
    assert!(!changes[1].contains("model:"));
    Ok(())
}
