use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::de::{self, DeserializeOwned, Visitor};

use super::*;
use crate::config::{Config, RoutinesConfig};

/// Captures the serde field names a derived `Deserialize` asks for, without values.
struct FieldProbe<'a>(&'a mut Option<&'static [&'static str]>);

impl<'de> de::Deserializer<'de> for FieldProbe<'_> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::custom("not a struct"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        fields: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Self::Error> {
        *self.0 = Some(fields);
        Err(de::Error::custom("probed"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map enum
        identifier ignored_any
    }
}

/// Field names of `T`, without camelCase aliases of a snake_case field.
fn fields_of<T: DeserializeOwned>() -> Vec<&'static str> {
    let mut fields = None;
    let _ = T::deserialize(FieldProbe(&mut fields));
    let fields = fields.unwrap_or_else(|| panic!("{} is not a struct", std::any::type_name::<T>()));
    let snake = |name: &str| {
        name.chars().fold(String::new(), |mut out, c| {
            if c.is_ascii_uppercase() {
                out.push('_');
                out.push(c.to_ascii_lowercase());
            } else {
                out.push(c);
            }
            out
        })
    };
    fields
        .iter()
        .copied()
        .filter(|name| {
            !(name.chars().any(|c| c.is_ascii_uppercase())
                && fields.contains(&snake(name).as_str()))
        })
        .collect()
}

fn struct_registry() -> Vec<(&'static str, Vec<&'static str>)> {
    use crate::config::*;
    vec![
        ("", fields_of::<Config>()),
        ("server", fields_of::<ServerConfig>()),
        (
            "decision_gate",
            fields_of::<decision_gate::DecisionGateConfig>(),
        ),
        (
            "decision_gate.features",
            fields_of::<decision_gate::Features>(),
        ),
        (
            "decision_gate.features.api",
            fields_of::<decision_gate::FeaturePolicy>(),
        ),
        ("discord", fields_of::<DiscordConfig>()),
        ("discord.bots.*", fields_of::<BotConfig>()),
        ("discord.bots.*.auth", fields_of::<DiscordBotAuthConfig>()),
        ("providers.*", fields_of::<ProviderConfig>()),
        ("mcp_servers.*", fields_of::<McpServerConfig>()),
        ("agents.*", fields_of::<AgentDef>()),
        ("agents.*.claude", fields_of::<AgentClaudeConfig>()),
        ("agents.*.channels.*", fields_of::<AgentChannelConfig>()),
        ("integrations", fields_of::<IntegrationsConfig>()),
        ("github", fields_of::<GitHubConfig>()),
        ("data", fields_of::<DataConfig>()),
        ("database", fields_of::<DatabaseConfig>()),
        ("cluster", fields_of::<ClusterConfig>()),
        (
            "cluster.gateway_handback_breaker",
            fields_of::<runtime_profile::GatewayHandbackBreakerConfig>(),
        ),
        ("cluster.nodes.*", fields_of::<ClusterNodeConfig>()),
        (
            "cluster.intake_routing",
            fields_of::<ClusterIntakeRoutingConfig>(),
        ),
        ("kanban", fields_of::<KanbanConfig>()),
        ("runtime", fields_of::<RuntimeSettingsConfig>()),
        ("routines", fields_of::<RoutinesConfig>()),
        ("onboarding", fields_of::<OnboardingConfig>()),
        ("memory", fields_of::<MemoryConfig>()),
        ("memory.file", fields_of::<FileMemoryConfig>()),
        ("memory.mcp", fields_of::<McpMemoryConfig>()),
        (
            "prompt_manifest_retention",
            fields_of::<PromptManifestRetentionConfig>(),
        ),
        (
            "tui_o",
            fields_of::<crate::services::tui_o::shadow::tap::TuiOConfig>(),
        ),
        (
            "tui_o.writer",
            fields_of::<crate::services::tui_o::shadow::tap::WriterChannelsConfig>(),
        ),
        (
            "tui_o.tool_cards",
            fields_of::<crate::services::tui_o::shadow::tap::ToolCardsConfig>(),
        ),
        (
            "tui_o.turn",
            fields_of::<crate::services::tui_o::turn_mode::TurnConfig>(),
        ),
        (
            "agy_acp",
            fields_of::<crate::services::agy_acp::AgyAcpConfig>(),
        ),
        ("session_hosts", fields_of::<SessionHostsConfig>()),
    ]
}

/// serde lists aliases among field names; camelCase ones are dropped in `fields_of`.
const ALIASES: &[&str] = &["agents.*.channels.*.channel_name"];

/// The struct registry introspects `path` itself or something below it.
fn expanded(prefixes: &BTreeSet<&str>, path: &str) -> bool {
    prefixes
        .iter()
        .any(|prefix| *prefix == path || is_ancestor(path, prefix))
}

fn is_ancestor(ancestor: &str, path: &str) -> bool {
    path.len() > ancestor.len()
        && path.starts_with(ancestor)
        && path.as_bytes()[ancestor.len()] == b'.'
}

/// Every struct path registered here is a subtree; its own fields must each be classified.
#[test]
fn every_config_field_is_classified_exactly_once() {
    let structs = struct_registry();
    let prefixes: BTreeSet<&str> = structs.iter().map(|(prefix, _)| *prefix).collect();
    let mut leaves = Vec::new();
    for (prefix, fields) in &structs {
        for field in fields {
            let path = if prefix.is_empty() {
                field.to_string()
            } else {
                format!("{prefix}.{field}")
            };
            if !expanded(&prefixes, &path) && !ALIASES.contains(&path.as_str()) {
                leaves.push(path);
            }
        }
    }
    let rows: Vec<&str> = FIELDS.iter().map(|field| field.path).collect();
    let mut problems = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if rows[..i].contains(row) {
            problems.push(format!("duplicate row {row}"));
        }
        if let Some(outer) = rows.iter().find(|other| is_ancestor(other, row)) {
            problems.push(format!("{row} overlaps {outer}"));
        }
        let covers = leaves
            .iter()
            .any(|leaf| leaf == row || is_ancestor(row, leaf));
        if !covers {
            problems.push(format!("{row} names no config field"));
        }
        let subtree = expanded(&prefixes, row);
        let field = &FIELDS[i];
        if subtree && field.class != ReloadClass::Restart {
            problems.push(format!(
                "{row} is a whole subtree but {}",
                field.class.as_str()
            ));
        }
    }
    for leaf in &leaves {
        let covering = rows
            .iter()
            .filter(|row| *row == leaf || is_ancestor(row, leaf))
            .count();
        if covering != 1 {
            problems.push(format!("{leaf} is covered by {covering} rows"));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// The committed `docs/config-reload-classes.md`.
fn render_markdown() -> String {
    let mut out = String::from(
        "# Config Reload Classes\n\n\
         <!-- Generated from src/config/reload_classes/table.rs; do not edit by hand. -->\n\
         <!-- Regenerate: ADK_WRITE_RELOAD_CLASSES_DOC=1 cargo test --lib config::reload_classes:: -->\n\n\
         When an edit to `agentdesk.yaml` takes effect. Config hot reload stores every\n\
         valid edit in the live snapshot, but only `live` fields act on it. A change to a\n\
         `restart` or `seeded-at-boot` field logs one WARN line naming the field.\n\n\
         Daemon snapshot readers retain the last validated boot/reload value when hot reload\n\
         is disabled or its watcher cannot start. The bot or standalone server owns the watcher;\n\
         ending the HTTP task does not stop it. The config directory is polled every two\n\
         seconds with content comparison, independently of native filesystem notifications.\n\n\
         - `live`: read from the live snapshot (or disk) at use time.\n\
         - `restart`: captured at boot or on first access; restart to apply.\n\
         - `seeded-at-boot`: copied into the DB/kv at boot, and runtime readers read that\n  \
           copy; restart to re-seed.\n\n\
         `*` stands for any map key or list item.\n\n\
         | Field | Class | Read or captured by |\n|---|---|---|\n",
    );
    for field in FIELDS {
        out.push_str(&format!(
            "| `{}` | {} | {} |\n",
            field.path,
            field.class.as_str(),
            field.reader
        ));
    }
    out
}

#[test]
fn routines_config_values_preserve_public_contract() {
    let defaults: RoutinesConfig = serde_yaml::from_str("{}").expect("empty routines YAML");
    assert_eq!(
        defaults,
        RoutinesConfig {
            enabled: false,
            dir: PathBuf::from("./routines"),
            additional_dirs: Vec::new(),
            tick_interval_secs: 30,
            max_due_per_tick: 10,
            default_timezone: "Asia/Seoul".into(),
            max_checkpoint_bytes: 256 * 1024,
            hot_reload: true,
            stale_paused_alert_secs: 0,
            stale_paused_alert_ttl_secs: 24 * 60 * 60,
            failure_pause_auto_resume_secs: 0,
            startup_grace_secs: 120,
            max_consecutive_failures: 3,
        }
    );
    assert!(crate::config::is_default(&defaults));

    let configured: RoutinesConfig = serde_yaml::from_str(
        "additional_dirs:
  - ./team-routines
  - ./routines
  - ./ops-routines
  - ./team-routines",
    )
    .expect("routines YAML with additional directories");
    assert_eq!(
        configured.script_dirs(),
        ["./routines", "./team-routines", "./ops-routines"].map(PathBuf::from)
    );

    let definition = std::any::type_name::<RoutinesConfig>();
    assert!(
        definition.ends_with("::config::routines_config::RoutinesConfig"),
        "unexpected RoutinesConfig definition: {definition}"
    );
}

#[test]
fn retired_dm_agent_is_ignored_without_changing_owner_settings() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tracing_subscriber::prelude::*;

    struct Warnings(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let metadata = event.metadata();
            if metadata.target().ends_with("::config::discord")
                && *metadata.level() == tracing::Level::WARN
                && metadata.fields().field("key").is_some()
            {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    crate::logging::test_capture::pin_callsite_interest();
    let warnings = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Warnings(warnings.clone()));
    tracing::subscriber::with_default(subscriber, || {
        let active = "server: {}\ndiscord:\n  owner_id: '91'\n  guild_id: '92'\n";
        let current: Config = serde_yaml::from_str(active).unwrap();
        for value in [
            "former-agent",
            "null",
            "42",
            "[former-agent]",
            "{agent: former-agent}",
        ] {
            let yaml = format!("{active}  dm_default_agent: {value}\n");
            let loaded: Config = serde_yaml::from_str(&yaml).unwrap();
            assert_eq!(loaded.discord.owner_id, Some(91));
            assert_eq!(loaded.discord, current.discord);
            assert!(!format!("{:?}", loaded.discord).contains("former-agent"));
            assert!(
                serde_yaml::to_value(&loaded.discord)
                    .unwrap()
                    .get("dm_default_agent")
                    .is_none()
            );
        }
    });
    assert_eq!(warnings.load(Ordering::Relaxed), 1);
}

#[test]
fn retired_cluster_keys_keep_existing_yaml_parseable() {
    let config: Config = serde_yaml::from_str(
        "server: {}\ncluster:\n  enabled: true\n  role: hub\n  preferred_leader: node-a\n  \
         execution_slots: 2\n  intake_routing: {enabled: true}\n",
    )
    .unwrap();
    assert!(config.cluster.enabled);
    assert!(config.cluster.intake_routing.enabled);
    assert_eq!(config.cluster.role, crate::config::ClusterRole::Hub);
    assert!(
        serde_yaml::to_value(&config.cluster)
            .unwrap()
            .get("preferred_leader")
            .is_none()
    );
}

#[test]
fn intake_routing_rejects_capacity_aware() {
    let error = serde_yaml::from_str::<Config>(
        "server: {}\ncluster:\n  intake_routing: {capacity_aware: true}\n",
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("unknown field `capacity_aware`"),
        "{error}"
    );
}

#[test]
fn removed_unread_keys_keep_existing_yaml_parseable() {
    let config: Config = serde_yaml::from_str(
        "server: {}\nreview_mcp_allowlist: [memento]\nonboarding:\n  provider_options: [codex]\n  \
         default_provider: codex\nmemory:\n  file: {sam_path: old/sam, ltm_root: kept/ltm}\n\
         tui_o:\n  writer: {late_adopt: true, channels: [41]}\n",
    )
    .unwrap();
    assert!(config.tui_o.unwrap().writer.channels.contains(&41));
    assert_eq!(config.onboarding.default_provider.as_deref(), Some("codex"));
    assert_eq!(config.memory.unwrap().file.ltm_root, "kept/ltm");
}

#[test]
fn generated_doc_matches_the_table() {
    let doc = std::path::Path::new(crate::runtime_layout::REPO_ROOT)
        .join("docs/config-reload-classes.md");
    let rendered = render_markdown();
    if std::env::var_os("ADK_WRITE_RELOAD_CLASSES_DOC").is_some() {
        std::fs::write(&doc, &rendered).unwrap();
    }
    let committed = std::fs::read_to_string(&doc).unwrap_or_default();
    assert!(
        committed == rendered,
        "docs/config-reload-classes.md is stale; regenerate with \
         ADK_WRITE_RELOAD_CLASSES_DOC=1 cargo test --lib config::reload_classes::"
    );
}

#[test]
fn memory_config_types_preserve_yaml_defaults() {
    use std::any::type_name;

    use crate::config::{
        FileMemoryConfig, McpMemoryConfig, MemoryConfig, SharedKnowledgeInjection,
    };

    for name in [
        type_name::<MemoryConfig>(),
        type_name::<FileMemoryConfig>(),
        type_name::<McpMemoryConfig>(),
    ] {
        let (module, _) = name.rsplit_once("::").unwrap();
        assert!(
            module.ends_with("::config::agent_memory"),
            "unexpected declaration path: {name}"
        );
    }

    let memory: MemoryConfig = serde_yaml::from_str("{}").unwrap();
    let file: FileMemoryConfig = serde_yaml::from_str("{}").unwrap();
    let mcp: McpMemoryConfig = serde_yaml::from_str("{}").unwrap();
    assert_eq!(memory.backend, "auto");
    assert_eq!(memory.file, file);
    assert_eq!(
        file.sak_path,
        "memories/shared-agent-knowledge/shared_knowledge.md"
    );
    assert_eq!(file.ltm_root, "memories/long-term");
    assert_eq!(memory.mcp, mcp);
    assert!(mcp.endpoint.is_empty());
    assert!(mcp.access_key_env.is_empty());
    assert_eq!(
        memory.shared_knowledge_injection,
        SharedKnowledgeInjection::Auto
    );

    let yaml = serde_yaml::to_value(&memory).unwrap();
    let fields = yaml.as_mapping().unwrap();
    assert!(!fields.contains_key("shared_knowledge_injection"));
    assert_eq!(
        MemoryConfig::default(),
        MemoryConfig {
            backend: String::new(),
            ..memory
        }
    );
}

#[test]
fn kanban_review_values_preserve_yaml_contract() {
    use crate::config::KanbanConfig;

    let config: Config = serde_yaml::from_str("server: {}\nkanban: {}\n").unwrap();
    assert_eq!(config.kanban, KanbanConfig::default());
    let serialized = serde_yaml::to_value(&config).unwrap();
    assert!(serialized.get("kanban").is_none());

    let yaml = "server: {}\nkanban:\n  relay_alert_threshold: 7\n";
    let config: Config = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(config.kanban.relay_alert_threshold, Some(7));
    let serialized = serde_yaml::to_value(&config).unwrap();
    let input: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(serialized["kanban"], input["kanban"]);
}
