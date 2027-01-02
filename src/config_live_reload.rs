use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use notify::{EventKind, PollWatcher, RecursiveMode, Watcher};

use crate::config::Config;
use crate::config::reload_classes::ReloadClass;
use crate::config::runtime_settings::BootWriterReader;

#[cfg(test)]
#[path = "config/poll_watcher_tests.rs"]
mod poll_watcher_tests;

static LIVE_UPDATES: OnceLock<tokio::sync::watch::Sender<Option<Arc<Config>>>> = OnceLock::new();

const DEBOUNCE: Duration = Duration::from_millis(500);

const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[cfg(all(any(test, feature = "test-support"), unix))]
pub const DEBOUNCE_FOR_TEST: Duration = DEBOUNCE;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub const POLL_INTERVAL_FOR_TEST: Duration = POLL_INTERVAL;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadOutcome {
    Applied { restart_required: Vec<&'static str> },
    Rejected { error: String },
}

pub fn install(config: Config) {
    store(Arc::new(config));
}

pub fn current() -> Option<Arc<Config>> {
    LIVE_UPDATES.get()?.borrow().clone()
}

pub fn default_channel_provider() -> Option<crate::domain::provider::ProviderKind> {
    current().unwrap_or_default().effective_default_provider()
}

pub fn thinking_translate_endpoint() -> Option<String> {
    current()?.agy_acp.thinking_translate_endpoint.clone()
}

pub(crate) fn followup_prompt_ready_timeout(default: Duration) -> Duration {
    current()
        .and_then(|cfg| cfg.runtime.followup_prompt_ready_timeout_secs)
        .filter(|secs| *secs > 0)
        .map(|secs| Duration::from_secs(secs.min(86_400)))
        .unwrap_or(default)
}

pub(crate) fn graceful_fallback_config(path_display: &str, reason: String) -> Config {
    if let Some(live) = current() {
        tracing::warn!(
            "  ⚠ {reason} — keeping the last validated live config (source: {path_display})"
        );
        return (*live).clone();
    }

    tracing::warn!("  ⚠ {reason} — using defaults");
    Config::default()
}

#[derive(Debug, Default)]
pub(crate) struct ChannelUpdates(tokio::sync::Mutex<std::sync::Weak<Config>>);

impl ChannelUpdates {
    pub(crate) async fn reconcile_channels(
        &self,
        config: &Arc<Config>,
        apply: impl AsyncFnOnce() -> anyhow::Result<bool>,
    ) -> bool {
        let Ok(mut applied) = self.0.try_lock() else {
            return false;
        };
        if std::ptr::eq(applied.as_ptr(), Arc::as_ptr(config)) {
            return true;
        }
        if !current().is_some_and(|live| Arc::ptr_eq(&live, config)) {
            return false;
        }
        match apply().await {
            Ok(false) => return false,
            Ok(true) => {}
            Err(error) => {
                tracing::warn!(%error, "keeping previous input channel policy");
                return false;
            }
        }
        *applied = Arc::downgrade(config);
        true
    }
}

pub fn subscribe() -> tokio::sync::watch::Receiver<Option<Arc<Config>>> {
    LIVE_UPDATES
        .get_or_init(|| tokio::sync::watch::channel(None).0)
        .subscribe()
}

fn store(config: Arc<Config>) {
    publish(Some(config));
}

static OPS_SINCE: AtomicI64 = AtomicI64::new(0);
static INITIAL_OPS: OnceLock<i64> = OnceLock::new();

pub fn ops_alerts_since() -> Option<(i64, bool)> {
    let since = OPS_SINCE.load(Ordering::Acquire);
    (since != 0).then(|| (since, INITIAL_OPS.get() == Some(&since)))
}

fn publish(config: Option<Arc<Config>>) {
    let enabled = config
        .as_ref()
        .is_some_and(|c| c.workspaces.values().any(|s| s.ops_alerts));
    let since = if enabled {
        ops_alerts_since().map_or_else(|| chrono::Utc::now().timestamp_micros(), |(at, _)| at)
    } else {
        0
    };
    INITIAL_OPS.get_or_init(|| since);
    OPS_SINCE.store(since, Ordering::Release);
    LIVE_UPDATES
        .get_or_init(|| tokio::sync::watch::channel(None).0)
        .send_replace(config);
}

pub fn restart_required_changes(
    old: &Config,
    new: &Config,
    boot: BootWriterReader,
) -> Vec<&'static str> {
    crate::config::reload_classes::changed_non_live(old, new, boot)
        .into_iter()
        .map(|field| field.path)
        .collect()
}

fn log_applied(path: &Path, restart_required: &[&'static str]) {
    if restart_required.is_empty() {
        tracing::info!(path = %path.display(), "config hot-reload applied");
        return;
    }
    let of = |class| {
        restart_required
            .iter()
            .filter(|field| crate::config::reload_classes::class_of(field) == Some(class))
            .copied()
            .collect::<Vec<_>>()
            .join(",")
    };
    tracing::debug!(
        path = %path.display(),
        restart = of(ReloadClass::Restart),
        seeded_at_boot = of(ReloadClass::SeededAtBoot),
        "config hot-reload stored the edit, but these fields take effect only after a restart (seeded-at-boot fields are re-seeded into the DB/kv at boot)"
    );
}

pub fn reload_from_path(path: &Path, boot: BootWriterReader) -> ReloadOutcome {
    match crate::config::load_from_path(path) {
        Ok(new_config) => {
            let restart_required = current()
                .map(|old| restart_required_changes(&old, &new_config, boot))
                .unwrap_or_default();
            store(Arc::new(new_config));
            ReloadOutcome::Applied { restart_required }
        }
        Err(error) => ReloadOutcome::Rejected {
            error: format!("{error:#}"),
        },
    }
}

pub struct ConfigHotReloadGuard {
    _watcher: Option<PollWatcher>,
    join: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl Drop for ConfigHotReloadGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

pub fn start(path: PathBuf, enabled: bool, boot: BootWriterReader) -> Option<ConfigHotReloadGuard> {
    if !enabled {
        return None;
    }
    let Some(dir) = path.parent().map(Path::to_path_buf) else {
        tracing::warn!(
            path = %path.display(),
            "config hot-reload: config path has no parent dir; retaining the last validated config until restart"
        );
        return None;
    };
    if !dir.exists() {
        tracing::warn!(
            dir = %dir.display(),
            "config hot-reload: config directory does not exist; retaining the last validated config until restart"
        );
        return None;
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = match PollWatcher::new(
        move |res: notify::Result<notify::Event>| {
            let event = match res {
                Ok(event) => event,
                Err(error) => {
                    tracing::warn!(%error, "config hot-reload: file scan failed; keeping the last validated config");
                    return;
                }
            };
            if matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            ) {
                let _ = tx.send(event);
            }
        },
        notify::Config::default()
            .with_poll_interval(POLL_INTERVAL)
            .with_compare_contents(true),
    ) {
        Ok(watcher) => watcher,
        Err(error) => {
            tracing::warn!(%error, "config hot-reload: failed to create watcher; retaining the last validated config until restart");
            return None;
        }
    };
    if let Err(error) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
        tracing::warn!(%error, dir = %dir.display(), "config hot-reload: watch failed; retaining the last validated config until restart");
        return None;
    }

    let stop = Arc::new(AtomicBool::new(false));
    let stop_worker = stop.clone();
    let target_name = path.file_name().map(std::ffi::OsString::from);
    let path_display = path.display().to_string();
    let join = std::thread::Builder::new()
        .name("config-hot-reload".into())
        .spawn(move || {
            let mut last_reload: Option<Instant> = None;
            loop {
                if stop_worker.load(Ordering::Acquire) {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(event) => {
                        if stop_worker.load(Ordering::Acquire) {
                            break;
                        }
                        let hub_org = event.paths.iter().any(|p| p.ends_with("org.yaml"))
                            && current().is_some_and(|c| {
                                c.cluster.enabled && c.cluster.role == crate::config::ClusterRole::Hub
                            });
                        let touches_target = target_name.as_ref().is_none_or(|name| {
                            event
                                .paths
                                .iter()
                                .any(|p| p.file_name() == Some(name.as_os_str()))
                        });
                        if !touches_target && !hub_org {
                            continue;
                        }
                        if last_reload.is_some_and(|at| at.elapsed() < DEBOUNCE) {
                            while rx.try_recv().is_ok() {}
                            continue;
                        }
                        while rx.try_recv().is_ok() {}
                        last_reload = Some(Instant::now());
                        match reload_from_path(&path, boot) {
                            ReloadOutcome::Applied { restart_required } => {
                                log_applied(&path, &restart_required);
                            }
                            ReloadOutcome::Rejected { error } => {
                                tracing::warn!(
                                    path = %path.display(),
                                    %error,
                                    "config hot-reload rejected invalid config; keeping running config"
                                );
                            }
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    if join.is_none() {
        tracing::warn!(
            "config hot-reload: failed to spawn worker thread; retaining the last validated config until restart"
        );
        return None;
    }

    tracing::info!(path = %path_display, "config file hot-reload watching enabled");
    Some(ConfigHotReloadGuard {
        _watcher: Some(watcher),
        join,
        stop,
    })
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestLiveGuard {
    previous: Option<Arc<Config>>,
    _lock: Option<crate::config::test_env_lock::SharedTestEnvLockGuard>,
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestLiveGuard {
    fn drop(&mut self) {
        crate::config::test_env_lock::assert_shared_test_env_lock_held();
        publish(self.previous.clone());
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_live_guard(
    lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
) -> TestLiveGuard {
    let previous = current();
    TestLiveGuard {
        previous,
        _lock: Some(lock),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_live_guard_after_shared_test_env_lock() -> TestLiveGuard {
    crate::config::test_env_lock::assert_shared_test_env_lock_held();
    TestLiveGuard {
        previous: current(),
        _lock: None,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn enable_channel_ai_switch_for_test() -> TestLiveGuard {
    let guard = test_live_guard_after_shared_test_env_lock();
    let mut config = current().as_deref().cloned().unwrap_or_default();
    config.discord.channel_ai_switch = config
        .agents
        .iter()
        .map(|agent| agent.id.clone())
        .chain(
            [
                "solo",
                "pair",
                "shared",
                "auto-solo",
                "auto-pair",
                "switch",
                "thread",
                "thread-start-agent",
                "parent-link-expert",
                "setup-golden",
                "commands",
                "custody-agent",
                "clear-entry",
            ]
            .map(String::from),
        )
        .collect();
    install(config);
    guard
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_o::channel_policy::writer_boot;

    fn global_test_guard() -> TestLiveGuard {
        test_live_guard(crate::config::test_env_lock::acquire_shared_test_env_lock())
    }

    fn write(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
    }

    fn test_bot(token: &str) -> crate::config::BotConfig {
        crate::config::BotConfig {
            token: Some(token.to_string()),
            provider: Some("claude".to_string()),
            agent: Some("dispatcher".to_string()),
            auth: crate::config::DiscordBotAuthConfig {
                allowed_channel_ids: Some(vec![42]),
                ..crate::config::DiscordBotAuthConfig::default()
            },
        }
    }
    fn test_agent_with_claude_channel(
        channel_id: &str,
        tui_hosting: Option<bool>,
        runtime: Option<&str>,
    ) -> crate::config::AgentDef {
        crate::config::AgentDef {
            id: "dispatcher".to_string(),
            kind: None,
            name: "Dispatcher".to_string(),
            name_ko: None,
            provider: "codex".to_string(),
            channels: crate::config::AgentChannels::new().with(
                "claude",
                crate::config::AgentChannelConfig {
                    id: Some(channel_id.to_string()),
                    provider: Some("claude".to_string()),
                    tui_hosting,
                    runtime: runtime.map(str::to_string),
                    ..crate::config::AgentChannelConfig::default()
                },
            ),
            peer_keywords: Vec::new(),
            peer_directory: true,
            link_previews: false,
            avatar_emoji: None,
            preferred_intake_node_labels: None,
            o_home: None,
            memory_group: None,
            claude: Default::default(),
        }
    }

    #[test]
    fn channel_ai_switch_reloads_lists_and_rejects_global_enable() {
        let _guard = global_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        let yaml = |discord: &str| format!("server:\n  port: 8791\ndiscord: {{{discord}}}\n");
        for discord in ["", "channel_ai_switch: false", "channel_ai_switch: []"] {
            write(&path, &yaml(discord));
            let config = crate::config::load_from_path(&path).unwrap();
            assert!(config.discord.channel_ai_switch.is_empty());
            install(config);
        }
        write(&path, &yaml("channel_ai_switch: [test-left]"));
        assert!(matches!(
            reload_from_path(&path, writer_boot),
            ReloadOutcome::Applied { .. }
        ));
        assert_eq!(current().unwrap().discord.channel_ai_switch, ["test-left"]);
        let invalid = yaml("channel_ai_switch: true");
        write(&path, &invalid);
        let error = serde_yaml::from_str::<Config>(&invalid).err().unwrap();
        assert!(error.to_string().contains("agent IDs"));
        assert!(matches!(
            reload_from_path(&path, writer_boot),
            ReloadOutcome::Rejected { .. }
        ));
        assert_eq!(current().unwrap().discord.channel_ai_switch, ["test-left"]);
        write(&path, &yaml("channel_ai_switch: []"));
        assert!(matches!(
            reload_from_path(&path, writer_boot),
            ReloadOutcome::Applied { .. }
        ));
        assert!(current().unwrap().discord.channel_ai_switch.is_empty());
    }

    #[test]
    fn reload_applies_valid_config() {
        let _guard = global_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        write(&path, "server:\n  port: 8791\n");
        install(crate::config::load_from_path(&path).unwrap());

        write(&path, "server:\n  port: 8799\n");
        let outcome = reload_from_path(&path, writer_boot);
        assert!(matches!(outcome, ReloadOutcome::Applied { .. }));
        assert_eq!(current().unwrap().server.port, 8799);
    }

    #[test]
    fn reload_rejects_invalid_config_and_keeps_current() {
        let _guard = global_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        write(&path, "server:\n  port: 8791\n");
        install(crate::config::load_from_path(&path).unwrap());
        let before = current().unwrap().server.port;

        write(&path, "server:\n  port: : not valid yaml :::\n");
        let outcome = reload_from_path(&path, writer_boot);
        assert!(matches!(outcome, ReloadOutcome::Rejected { .. }));
        assert_eq!(
            current().unwrap().server.port,
            before,
            "rejected reload must not mutate the live snapshot"
        );
    }

    #[test]
    fn load_graceful_uses_live_snapshot_when_file_is_invalid() {
        let _guard = global_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        let mut config = crate::config::Config::default();
        config.server.port = 8797;
        crate::config::save_to_path(&path, &config).unwrap();
        install(crate::config::load_from_path(&path).unwrap());

        let _config_path = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &path,
        );
        write(&path, "server:\n  port: : invalid yaml\n");

        let loaded = crate::config::load_graceful();
        assert_eq!(loaded.server.port, 8797);
    }

    #[test]
    fn restart_required_changes_flags_infra_sections() {
        let mut old = Config::default();
        old.server.port = 8791;
        let mut new = old.clone();

        assert!(restart_required_changes(&old, &new, writer_boot).is_empty());

        new.server.port = 9000;
        assert_eq!(
            restart_required_changes(&old, &new, writer_boot),
            vec!["server.port"]
        );

        new = old.clone();
        new.data.dir = old.data.dir.join("moved");
        assert_eq!(
            restart_required_changes(&old, &new, writer_boot),
            vec!["data.dir"]
        );
    }

    #[test]
    fn restart_required_changes_detects_discord_token_only_rotation() {
        let mut old = Config::default();
        old.discord
            .bots
            .insert("notify".to_string(), test_bot("old"));
        let mut new = old.clone();
        new.discord.bots.get_mut("notify").unwrap().token = Some("new".to_string());

        assert_eq!(
            restart_required_changes(&old, &new, writer_boot),
            vec!["discord.bots.*.token"]
        );
    }

    #[test]
    fn restart_required_changes_detects_server_auth_token_presence_flip() {
        let mut old = Config::default();
        old.server.auth_token = Some("dashboard-secret-token".to_string());
        let mut new = old.clone();
        new.server.auth_token = None;

        assert_eq!(
            restart_required_changes(&old, &new, writer_boot),
            vec!["server.auth_token"]
        );
        assert_eq!(
            restart_required_changes(&new, &old, writer_boot),
            vec!["server.auth_token"]
        );

        let mut rotated = old.clone();
        rotated.server.auth_token = Some("rotated-secret-token".to_string());
        assert_eq!(
            restart_required_changes(&old, &rotated, writer_boot),
            vec!["server.auth_token"]
        );
    }

    #[test]
    fn auto_models_reload_rejects_invalid_values_with_reason_and_keeps_previous() {
        let _guard = global_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        let yaml =
            |body: &str| format!("server: {{port: 8791}}\ndiscord: {{auto_models: {{{body}}}}}\n");

        write(&path, "server: {port: 8791}\n");
        let default_cfg = crate::config::load_from_path(&path).unwrap();
        assert_eq!(
            default_cfg.discord.auto_models,
            crate::config::AutoModelsConfig::default()
        );
        install(default_cfg);

        write(
            &path,
            &yaml(
                "providers: {claude: {middle: [sonnet], highest: [opus]}}, difficulties: {극상: {first_company: agy}}, work_agents: [custom-coder], similar_lead: 3.5",
            ),
        );
        assert_eq!(
            reload_from_path(&path, writer_boot),
            ReloadOutcome::Applied {
                restart_required: Vec::new()
            }
        );
        let saved = current().unwrap().discord.auto_models.clone();
        assert_eq!(saved.similar_lead, Some(3.5));

        for (body, expected) in [
            ("providers: {openai: {}}", "unknown provider"),
            ("providers: {gemini: {}}", "unknown provider"),
            (
                "providers: {antigravity: {}, agy: {}}",
                "duplicate provider",
            ),
            ("providers: {claude: {id_prefix: ''}}", "id_prefix"),
            (
                "providers: {claude: {id_prefix: \"cl\\nade\"}}",
                "id_prefix",
            ),
            ("providers: {claude: {middle: ['']}}", "model family"),
            (
                "providers: {claude: {middle: ['sonnet bad']}}",
                "model family",
            ),
            ("providers: {claude: {highest: ['  ']}}", "model family"),
            (
                "providers: {claude: {highest: [\"opus\\n\"]}}",
                "model family",
            ),
            ("difficulties: {보통: {tier: middle}}", "unknown difficulty"),
            ("difficulties: {중: {tier: lowest}}", "invalid tier"),
            ("difficulties: {중: {effort: turbo}}", "invalid effort"),
            (
                "difficulties: {극상: {first_company: openai}}",
                "unknown provider",
            ),
            ("work_agents: ['']", "work_agents"),
            ("work_agents: ['  ']", "work_agents"),
            ("work_agents: [' padded ']", "work_agents"),
            ("work_agents: [\"bad\\nid\"]", "work_agents"),
            ("similar_lead: .nan", "similar_lead"),
            ("similar_lead: .inf", "similar_lead"),
            ("similar_lead: -0.5", "similar_lead"),
            ("similar_lead: 100.5", "similar_lead"),
            ("simlar_lead: 5.0", "unknown field"),
        ] {
            write(&path, &yaml(body));
            let ReloadOutcome::Rejected { error } = reload_from_path(&path, writer_boot) else {
                panic!("expected rejection for {body:?}");
            };
            assert!(
                error.contains(expected),
                "expected {expected:?} in {error:?} for {body:?}"
            );
            assert_eq!(current().unwrap().discord.auto_models, saved);
        }
    }
}
