use std::sync::{Arc, Mutex};

use tracing_subscriber::layer::SubscriberExt;

const CASE: &str = "ADK_TEST_RETIRED_PROVIDER_BOOT_CASE";

fn boot_config(provider: &str) -> crate::config::Config {
    serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"instance_id": "test-node", "capabilities": {"providers": [provider]}},
        "providers": {provider: {}},
        "agents": [{
            "id": "fixture-agent",
            "name": "fixture",
            "provider": provider,
            "channels": {provider: "1470000000000000001"},
        }],
        "discord": {"bots": {provider: {"provider": provider, "token": "fixture-token"}}},
    }))
    .unwrap()
}

struct RetiredWarnings(Arc<Mutex<usize>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for RetiredWarnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let meta = event.metadata();
        if *meta.level() == tracing::Level::WARN
            && meta.target().ends_with("::config::retired_providers")
        {
            *self.0.lock().unwrap() += 1;
        }
    }
}

/// The boot gate installs process-wide snapshots, so each case runs in its own child process.
#[tokio::test]
async fn retired_provider_config_boots_with_one_warning_and_no_retired_bot() {
    let Ok(provider) = std::env::var(CASE) else {
        let test = concat!(
            module_path!(),
            "::retired_provider_config_boots_with_one_warning_and_no_retired_bot"
        )
        .trim_start_matches(concat!(env!("CARGO_CRATE_NAME"), "::"));
        for provider in ["gemini", "grok", "opencode", "qwen", "claude"] {
            let root = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture"])
                .env(CASE, provider)
                .env("AGENTDESK_ROOT_DIR", root.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(stdout.contains("running 1 test"), "{stdout}");
            assert!(
                output.status.success(),
                "provider={provider}\nstdout={stdout}\nstderr={}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    };
    let warnings = Arc::new(Mutex::new(0));
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(RetiredWarnings(warnings.clone())),
    );
    let result =
        crate::bootstrap::prepare_and_install_boot_snapshots(&boot_config(&provider), None).await;
    assert!(result.is_ok(), "{result:?}");
    let refs = crate::config::retired_providers::retired_provider_refs(&boot_config(&provider));
    let retired = provider != "claude";
    assert_eq!(*warnings.lock().unwrap(), usize::from(retired));
    assert_eq!(
        refs.contains(&format!("cluster.capabilities.providers.{provider}")),
        retired
    );
    let launched: Vec<_> = crate::services::discord::load_discord_bot_launch_configs()
        .into_iter()
        .map(|bot| bot.provider)
        .collect();
    let expected = match provider.as_str() {
        "claude" => vec![crate::services::provider::ProviderKind::Claude],
        _ => Vec::new(),
    };
    assert_eq!(
        launched, expected,
        "a retired bot must not launch as another provider"
    );
}

/// A binding filed under a retired slot key still runs as the provider it names; only a retired
/// provider stops it.
#[test]
fn retirement_follows_the_binding_provider_not_its_slot_key() {
    let config: crate::config::Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{
            "id": "slot-agent",
            "name": "slot",
            "provider": "claude",
            "channels": {
                "qwen": {"id": "1470000000000000002", "provider": "claude"},
                "claude": {"id": "1470000000000000003", "provider": "qwen"},
            },
        }],
    }))
    .unwrap();
    assert_eq!(
        crate::config::retired_providers::retired_provider_refs(&config),
        ["agents.slot-agent.channels.claude"]
    );
    let runs = |key: &str, channel: serde_json::Value| {
        let channel = serde_json::from_value(channel).unwrap();
        crate::config::retired_providers::binding_runs(key, &channel)
    };
    assert!(runs(
        "qwen",
        serde_json::json!({"id": "1", "provider": "claude"})
    ));
    assert!(!runs(
        "claude",
        serde_json::json!({"id": "1", "provider": "qwen"})
    ));
    assert!(
        !runs("zz-future", serde_json::json!({"id": "1"})),
        "a slot naming no known provider does not run as the agent default"
    );
}

#[test]
fn retired_channel_warning_prefers_explicit_provider_over_key() {
    use serde_json::json;

    for (key, channel, warn) in [
        ("qwen", json!({"id": "1", "provider": "claude"}), false),
        ("claude", json!({"id": "1", "provider": "qwen"}), true),
        ("qwen", json!({"id": "1"}), true),
    ] {
        let mut config = boot_config("claude");
        config.agents[0].channels = serde_json::from_value(json!({(key): channel})).unwrap();
        let expected = warn.then(|| format!("agents.fixture-agent.channels.{key}"));
        assert_eq!(
            crate::config::retired_providers::retired_provider_refs(&config),
            expected.as_slice(),
            "key={key}, channel={channel}"
        );
    }
}
