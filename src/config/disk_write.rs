use super::{Config, McpServerConfig};

#[cfg(test)]
#[path = "disk_write_snapshot_tests.rs"]
mod snapshot_tests;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::{
    DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
    value::StringDeserializer,
};
use serde_yaml::Value;
use std::path::{Path, PathBuf};

pub fn yaml_child<'a>(parent: &'a mut Value, key: &str) -> &'a mut Value {
    if !parent.is_mapping() {
        *parent = Value::Mapping(serde_yaml::Mapping::new());
    }
    let key = Value::String(key.to_string());
    let map = parent
        .as_mapping_mut()
        .expect("value was just normalized to a mapping");
    if !map.contains_key(&key) {
        map.insert(key.clone(), Value::Null);
    }
    map.get_mut(&key).expect("entry exists after the insert")
}

pub fn yaml_set(parent: &mut Value, key: &str, value: Value) {
    *yaml_child(parent, key) = value;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MigrationScope {
    Config,
    Hosts,
    Herdr,
}

struct WithoutLegacyIdle<D>(D, MigrationScope);
struct WithoutLegacyIdleVisitor<V>(V, MigrationScope);
struct WithoutLegacyIdleSeed<S>(S, MigrationScope);
struct WithoutLegacyIdleMap<A> {
    map: A,
    scope: MigrationScope,
    next: Option<MigrationScope>,
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for WithoutLegacyIdle<D> {
    type Error = D::Error;
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0
            .deserialize_any(WithoutLegacyIdleVisitor(visitor, self.1))
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .deserialize_struct(name, fields, WithoutLegacyIdleVisitor(visitor, self.1))
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
    }
}

impl<'de, V: Visitor<'de>> Visitor<'de> for WithoutLegacyIdleVisitor<V> {
    type Value = V::Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.expecting(f)
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.0.visit_map(WithoutLegacyIdleMap {
            map,
            scope: self.1,
            next: None,
        })
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        self.0.visit_seq(seq)
    }
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for WithoutLegacyIdleSeed<S> {
    type Value = S::Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.0.deserialize(WithoutLegacyIdle(deserializer, self.1))
    }
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for WithoutLegacyIdleMap<A> {
    type Error = A::Error;
    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        loop {
            let Some(key) = self.map.next_key::<String>()? else {
                return Ok(None);
            };
            if self.scope == MigrationScope::Herdr && key == "idle_workspace_minutes" {
                self.map.next_value::<IgnoredAny>()?;
                continue;
            }
            self.next = match (self.scope, key.as_str()) {
                (MigrationScope::Config, "session_hosts") => Some(MigrationScope::Hosts),
                (MigrationScope::Hosts, "herdr") => Some(MigrationScope::Herdr),
                _ => None,
            };
            return seed
                .deserialize(StringDeserializer::<A::Error>::new(key))
                .map(Some);
        }
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        match self.next.take() {
            Some(scope) => self.map.next_value_seed(WithoutLegacyIdleSeed(seed, scope)),
            None => self.map.next_value_seed(seed),
        }
    }
}

pub fn migrate_session_idle(document: &mut Value) -> bool {
    let Some(root) = document.as_mapping_mut() else {
        return false;
    };
    let Some(old) = root
        .get_mut("session_hosts")
        .and_then(|hosts| hosts.get_mut("herdr"))
        .and_then(Value::as_mapping_mut)
        .and_then(|herdr| herdr.remove("idle_workspace_minutes"))
    else {
        return false;
    };
    if !old.is_null() {
        let idle = root
            .entry("session_idle".into())
            .or_insert_with(|| Value::Mapping(Default::default()));
        if let Some(idle) = idle.as_mapping_mut() {
            idle.entry("close_minutes".into()).or_insert(old);
        }
    }
    true
}

pub fn parse_config_document(contents: &[u8]) -> Result<(Config, Option<String>)> {
    let mut document: Value = serde_yaml::from_slice(contents)?;
    let explicit_close = document
        .get("session_idle")
        .and_then(|idle| idle.get("close_minutes"))
        .is_some();
    if !migrate_session_idle(&mut document) {
        return Ok((serde_yaml::from_slice(contents)?, None));
    }
    let mut expected = Config::deserialize(WithoutLegacyIdle(
        serde_yaml::Deserializer::from_slice(contents),
        MigrationScope::Config,
    ))
    .map_err(|_| anyhow::anyhow!("invalid config before session idle migration"))?;
    preserve_string_scalars(&mut document, &typed_document(&expected)?);
    let rendered = serde_yaml::to_string(&document)
        .map_err(|_| anyhow::anyhow!("session idle migration could not serialize config"))?;
    let reread: Value = serde_yaml::from_str(&rendered)
        .map_err(|_| anyhow::anyhow!("session idle migration could not read config back"))?;
    anyhow::ensure!(
        document == reread,
        "session idle migration would change unrelated values"
    );
    let config: Config = serde_yaml::from_str(&rendered)
        .map_err(|_| anyhow::anyhow!("invalid config after session idle migration"))?;
    if !explicit_close {
        expected.session_idle.close_minutes = config.session_idle.close_minutes;
    }
    check_reads_back(&expected, &rendered)?;
    Ok((config, Some(rendered)))
}

pub(super) fn persist_migrated_config(
    path: &Path,
    original: &str,
    rendered: &str,
    config: &Config,
) -> Result<()> {
    anyhow::ensure!(
        std::fs::read_to_string(path)? == original,
        "config changed during session idle migration; retry the load"
    );
    write_rendered(path, rendered, config)
}

pub fn preserve_string_scalars(raw: &mut serde_yaml::Value, typed: &serde_yaml::Value) {
    use serde_yaml::Value;
    match (raw, typed) {
        (raw, Value::String(_)) => *raw = typed.clone(),
        (Value::Sequence(raw), Value::Sequence(typed)) => {
            for (raw, typed) in raw.iter_mut().zip(typed) {
                preserve_string_scalars(raw, typed);
            }
        }
        (Value::Mapping(raw), Value::Mapping(typed)) => {
            let original = std::mem::take(raw);
            let mut available = typed.clone();
            *raw = original
                .iter()
                .map(|(key, value)| {
                    let mut value = value.clone();
                    let matched = available.remove_entry(key).or_else(|| {
                        if key.is_string() {
                            return None;
                        }
                        let candidate = available
                            .keys()
                            .find(|candidate| {
                                !original.contains_key(*candidate)
                                    && candidate
                                        .as_str()
                                        .and_then(|s| serde_yaml::from_str::<Value>(s).ok())
                                        .as_ref()
                                        == Some(key)
                            })
                            .cloned()?;
                        available.remove_entry(&candidate)
                    });
                    if let Some((key, typed)) = matched {
                        preserve_string_scalars(&mut value, &typed);
                        (key, value)
                    } else {
                        (key.clone(), value)
                    }
                })
                .collect();
        }
        _ => {}
    }
}

pub fn typed_document(config: &Config) -> Result<Value, serde_yaml::Error> {
    let mut value = serde_yaml::to_value(config)?;
    yaml_set(
        yaml_child(&mut value, "server"),
        "auth_token",
        serde_yaml::to_value(&config.server.auth_token)?,
    );
    let bots = yaml_child(yaml_child(&mut value, "discord"), "bots");
    for (name, bot) in &config.discord.bots {
        yaml_set(
            yaml_child(bots, name),
            "token",
            serde_yaml::to_value(&bot.token)?,
        );
    }
    Ok(value)
}

fn disk_document(config: &Config) -> Result<Value, serde_yaml::Error> {
    let mut value = serde_yaml::to_value(config)?;
    if let Some(token) = &config.server.auth_token {
        yaml_set(
            yaml_child(&mut value, "server"),
            "auth_token",
            Value::String(token.clone()),
        );
    }
    for (name, bot) in &config.discord.bots {
        if let Some(token) = &bot.token {
            let bots = yaml_child(yaml_child(&mut value, "discord"), "bots");
            yaml_set(
                yaml_child(bots, name),
                "token",
                Value::String(token.clone()),
            );
        }
    }
    Ok(value)
}

pub fn check_round_trip(expected: &Config, rendered: &str) -> Result<()> {
    let actual: Config = serde_yaml::from_str(rendered)?;
    let expected = typed_document(expected)?;
    let actual = typed_document(&actual)?;
    if actual == expected {
        return Ok(());
    }
    let section = expected
        .as_mapping()
        .and_then(|sections| {
            sections
                .iter()
                .find(|(key, value)| actual.get(*key) != Some(*value))
        })
        .and_then(|(key, _)| key.as_str())
        .unwrap_or("unknown");
    bail!("config write would change typed section {section}")
}

fn check_reads_back(expected: &Config, rendered: &str) -> Result<()> {
    let mut actual: Config = serde_yaml::from_str(rendered)?;
    actual.runtime_source = expected.runtime_source.clone();
    if actual == *expected {
        return Ok(());
    }
    let section = differing_section(expected, &actual);
    bail!("config write would change typed section {section}")
}

fn differing_section(expected: &Config, actual: &Config) -> &'static str {
    macro_rules! first_difference {
        ($($field:ident),+) => {{
            let Config { $($field: _),+ } = expected;
            $(if expected.$field != actual.$field {
                return stringify!($field);
            })+
            "unknown"
        }};
    }
    first_difference!(
        runtime_source,
        server,
        decision_gate,
        discord,
        providers,
        shared_prompt,
        mcp_servers,
        agents,
        github,
        integrations,
        data,
        database,
        cluster,
        kanban,
        runtime,
        routines,
        onboarding,
        memory,
        prompt_manifest_retention,
        tui_o,
        session_hosts,
        session_idle,
        remote_agents,
        agy_acp,
        projects,
        workspaces,
        config_hot_reload
    )
}

fn has_secret(token: &Option<String>) -> bool {
    token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty())
}

fn read_config_on_disk(path: &Path) -> Result<Option<Config>> {
    let existing = match std::fs::read_to_string(path) {
        Ok(existing) => existing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Failed to read config {}", path.display()));
        }
    };
    parse_config_document(existing.as_bytes())
        .map(|(config, _)| Some(config))
        .with_context(|| format!("Failed to parse existing config {}", path.display()))
}

fn drop_injected_mcp_server(
    config: &mut Config,
    on_disk: Option<&Config>,
    injected: Option<(String, McpServerConfig)>,
) {
    if let Some((name, server)) = injected
        && !on_disk.is_some_and(|file| file.mcp_servers.contains_key(&name))
        && config.mcp_servers.get(&name) == Some(&server)
    {
        config.mcp_servers.remove(&name);
    }
}

fn without_runtime_derivations(path: &Path, config: &Config, on_disk: Option<&Config>) -> Config {
    let mut config = config.clone();
    drop_injected_mcp_server(&mut config, on_disk, super::default_memento_mcp_server());
    let Some(root) = super::runtime_root_for_config_path(path) else {
        return config;
    };
    let file = on_disk.cloned().unwrap_or_default();
    let resolves_to =
        |raw: &PathBuf, value: &PathBuf| super::resolve_runtime_path(&root, raw) == *value;
    for (value, raw) in [
        (&mut config.data.dir, &file.data.dir),
        (&mut config.routines.dir, &file.routines.dir),
    ] {
        if resolves_to(raw, value) {
            *value = raw.clone();
        }
    }
    let (raw_dirs, dirs) = (
        &file.routines.additional_dirs,
        &config.routines.additional_dirs,
    );
    if raw_dirs.len() == dirs.len()
        && raw_dirs
            .iter()
            .zip(dirs)
            .all(|(raw, value)| resolves_to(raw, value))
    {
        config.routines.additional_dirs = raw_dirs.clone();
    }
    config
}

fn check_disk_secrets_kept(path: &Path, config: &Config, on_disk: Option<&Config>) -> Result<()> {
    let Some(on_disk) = on_disk else {
        return Ok(());
    };
    if has_secret(&on_disk.server.auth_token) && !has_secret(&config.server.auth_token) {
        bail!(
            "config write would drop server.auth_token from {}",
            path.display()
        );
    }
    for (name, bot) in &on_disk.discord.bots {
        if has_secret(&bot.token)
            && config
                .discord
                .bots
                .get(name)
                .is_some_and(|next| !has_secret(&next.token))
        {
            bail!(
                "config write would drop discord.bots.{name}.token from {}",
                path.display()
            );
        }
    }
    Ok(())
}

pub fn render_config_for_path(path: &Path, config: &Config) -> Result<String> {
    let on_disk = read_config_on_disk(path)?;
    let config = &without_runtime_derivations(path, config, on_disk.as_ref());
    let rendered = serde_yaml::to_string(&disk_document(config)?)
        .with_context(|| format!("Failed to serialize config for {}", path.display()))?;
    check_reads_back(config, &rendered)
        .map_err(|error| anyhow::anyhow!("Refusing to write config {}: {error}", path.display()))?;
    check_disk_secrets_kept(path, config, on_disk.as_ref())?;
    Ok(rendered)
}

pub fn save_to_path(path: &Path, config: &Config) -> Result<()> {
    let rendered = render_config_for_path(path, config)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_rendered(path, &rendered, config)
}

fn write_rendered(path: &Path, rendered: &str, config: &Config) -> Result<()> {
    if super::config_contains_file_secrets(config) {
        crate::utils::secret_file::replace_secret_file(path, rendered)
            .with_context(|| format!("Failed to write config {}", path.display()))?;
    } else {
        replace_file(path, rendered)
            .with_context(|| format!("Failed to write config {}", path.display()))?;
    }
    Ok(())
}

fn replace_file(path: &Path, contents: &str) -> std::io::Result<()> {
    let target = crate::utils::secret_file::replacement_target(path)?;
    let dir = target
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::Builder::new()
        .prefix(".agentdesk-config-")
        .tempfile_in(dir)?;
    match std::fs::metadata(&target) {
        Ok(existing) => temp.as_file().set_permissions(existing.permissions())?,
        #[cfg(unix)]
        Err(_) => {
            use std::os::unix::fs::PermissionsExt;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o644))?;
        }
        #[cfg(not(unix))]
        Err(_) => {}
    }
    std::io::Write::write_all(&mut temp, contents.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&target).map(drop).map_err(|error| error.error)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use std::path::Path;

    pub(crate) const SERVER_TOKEN: &str = "server-secret-token";
    pub(crate) const BOT_TOKEN: &str = "keeper-bot-secret-token";

    pub fn write_secret_config(path: &Path, extra: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let yaml = format!(
            "server:\n  auth_token: {SERVER_TOKEN}\ndiscord:\n  bots:\n    keeper:\n      token: {BOT_TOKEN}\n      provider: claude\n{extra}"
        );
        std::fs::write(path, yaml).unwrap();
    }

    pub fn assert_secrets_on_disk(path: &Path) {
        let raw: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(raw["server"]["auth_token"].as_str(), Some(SERVER_TOKEN));
        assert_eq!(
            raw["discord"]["bots"]["keeper"]["token"].as_str(),
            Some(BOT_TOKEN)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    #[test]
    fn session_idle_migration_preserves_values_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        for (old, new, close, hours) in [
            ("135", "", 135, 48),
            ("0", "", 0, 48),
            ("null", "", 90, 48),
            (
                "135",
                "session_idle: {close_minutes: 7, auto_clear_hours: 3}\n",
                7,
                3,
            ),
            ("135", "session_idle: {auto_clear_hours: 3}\n", 135, 3),
        ] {
            let path = dir.path().join("idle.yaml");
            write_secret_config(
                &path,
                &format!(
                    "session_hosts:\n  herdr:\n    endpoints: {{}}\n    idle_workspace_minutes: {old}\n{new}data: {{dir: retained}}\nfuture_setting: {{value: retained}}\n"
                ),
            );
            let original: Value =
                serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let config = crate::config::load_from_path(&path).unwrap();
            assert_eq!(config.session_idle.close_minutes, close);
            assert_eq!(config.session_idle.auto_clear_hours, hours);
            let bytes = std::fs::read_to_string(&path).unwrap();
            let saved: Value = serde_yaml::from_str(&bytes).unwrap();
            assert_secrets_on_disk(&path);
            assert_eq!(saved["data"], original["data"]);
            assert_eq!(saved["future_setting"], original["future_setting"]);
            assert_eq!(
                saved["session_hosts"]["herdr"]["endpoints"],
                original["session_hosts"]["herdr"]["endpoints"]
            );
            assert!(
                saved["session_hosts"]["herdr"]
                    .get("idle_workspace_minutes")
                    .is_none()
            );
            assert_eq!(crate::config::load_from_path(&path).unwrap(), config);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
            save_to_path(&path, &config).unwrap();
            assert_secrets_on_disk(&path);
            assert!(
                !std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("idle_workspace_minutes")
            );
        }
        let path = dir.path().join("scalar.yaml");
        let raw = "server: {auth_token: 0x12}\ndiscord: {bots: {keeper: {token: 0x34, provider: claude}}}\ndatabase: {password: 0x56}\n";
        let expected: Config = serde_yaml::from_str(raw).unwrap();
        std::fs::write(
            &path,
            format!("{raw}session_hosts: {{herdr: {{idle_workspace_minutes: 12}}}}\n"),
        )
        .unwrap();
        let migrated = crate::config::load_from_path(&path).unwrap();
        assert_eq!(migrated.server.auth_token, expected.server.auth_token);
        assert_eq!(
            migrated.discord.bots["keeper"].token,
            expected.discord.bots["keeper"].token
        );
        assert_eq!(migrated.database.password, expected.database.password);
        let reloaded = crate::config::load_from_path(&path).unwrap();
        assert_eq!(reloaded, migrated);
        let path = dir.path().join("invalid.yaml");
        write_secret_config(
            &path,
            "session_hosts: {herdr: {idle_workspace_minutes: -1}}\n",
        );
        let original = std::fs::read(&path).unwrap();
        assert!(crate::config::load_from_path(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn save_refuses_to_drop_channel_settings_the_yaml_form_omits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        write_secret_config(
            &path,
            "agents:\n  - id: retained\n    name: Retained\n    channels:\n      future:\n        model: keep-model\n        workspace: keep-workspace\n",
        );
        let original = std::fs::read(&path).unwrap();
        let mut config = crate::config::load_from_path(&path).unwrap();
        config.shared_prompt = Some("/prompts/shared.md".to_string());

        let error = format!("{:#}", save_to_path(&path, &config).unwrap_err());

        assert!(error.contains("typed section agents"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn save_refuses_a_config_that_lost_a_secret_the_file_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        write_secret_config(&path, "");
        let original = std::fs::read(&path).unwrap();
        let loaded = crate::config::load_from_path(&path).unwrap();

        let mut no_server_token = loaded.clone();
        no_server_token.server.auth_token = None;
        let mut no_bot_token = loaded.clone();
        no_bot_token.discord.bots.get_mut("keeper").unwrap().token = None;
        for config in [no_server_token, no_bot_token] {
            let error = format!("{:#}", save_to_path(&path, &config).unwrap_err());
            assert!(error.contains("would drop"), "{error}");
            assert!(!error.contains(SERVER_TOKEN) && !error.contains(BOT_TOKEN));
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }

        let mut bot_removed = loaded;
        bot_removed.discord.bots.remove("keeper");
        save_to_path(&path, &bot_removed).unwrap();
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.server.auth_token.as_deref(), Some(SERVER_TOKEN));
        assert!(saved.discord.bots.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn save_replaces_the_file_instead_of_rewriting_it_in_place() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        write_secret_config(&path, "");
        let before = std::fs::metadata(&path).unwrap().ino();
        let mut config = crate::config::load_from_path(&path).unwrap();
        config.shared_prompt = Some("/prompts/shared.md".to_string());

        save_to_path(&path, &config).unwrap();

        assert_ne!(std::fs::metadata(&path).unwrap().ino(), before);
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["agentdesk.yaml"], "no temp file may be left behind");
        assert_secrets_on_disk(&path);
    }

    #[test]
    fn save_writes_back_the_relative_dirs_the_file_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        write_secret_config(&path, "data:\n  dir: data\n");
        let mut config = crate::config::load_from_path(&path).unwrap();
        assert!(
            config.data.dir.is_absolute(),
            "load resolves the dir against the runtime root"
        );
        config.shared_prompt = Some("/prompts/shared.md".to_string());

        save_to_path(&path, &config).unwrap();

        let raw: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["data"]["dir"].as_str(), Some("data"));
        assert_eq!(
            crate::config::load_from_path(&path).unwrap().data.dir,
            config.data.dir
        );
    }

    #[test]
    fn an_unchanged_injected_mcp_server_is_not_written() {
        let server = McpServerConfig {
            url: "https://memento.example/mcp".to_string(),
            auth: None,
        };
        let mut edited = server.clone();
        edited.url = "https://elsewhere.example/mcp".to_string();
        let injected = || Some(("memento".to_string(), server.clone()));
        let mut named = Config::default();
        named.mcp_servers = [("memento".to_string(), server.clone())].into();
        let mut config = Config::default();

        config.mcp_servers = [("memento".to_string(), server.clone())].into();
        drop_injected_mcp_server(&mut config, Some(&named), injected());
        assert_eq!(config.mcp_servers.get("memento"), Some(&server));
        drop_injected_mcp_server(&mut config, None, injected());
        assert!(config.mcp_servers.is_empty());

        config.mcp_servers = [("memento".to_string(), edited.clone())].into();
        drop_injected_mcp_server(&mut config, None, injected());
        assert_eq!(config.mcp_servers.get("memento"), Some(&edited));
    }

    #[test]
    fn a_save_writes_back_only_the_memento_server_the_file_names() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _key = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "MEMENTO_ACCESS_KEY",
            std::ffi::OsStr::new("memento-test-key"),
        );
        let (_, default): (_, crate::config::mcp_values::McpServerConfig) =
            crate::config::default_memento_mcp_server().expect("key is set");
        let dir = tempfile::tempdir().unwrap();
        let saved_url = |case: &str, extra: &str| {
            let path = dir.path().join(case).join("agentdesk.yaml");
            write_secret_config(&path, extra);
            let mut config = crate::config::load_from_path(&path).unwrap();
            config.shared_prompt = Some("/prompts/shared.md".to_string());
            save_to_path(&path, &config).unwrap();
            let raw: serde_yaml::Value =
                serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            raw["mcp_servers"]["memento"]["url"]
                .as_str()
                .map(str::to_string)
        };

        assert_eq!(saved_url("injected", ""), None);
        let source = dir.path().join("source").join("agentdesk.yaml");
        write_secret_config(&source, "");
        let fresh = dir.path().join("fresh").join("agentdesk.yaml");
        save_to_path(&fresh, &crate::config::load_from_path(&source).unwrap()).unwrap();
        let raw: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(&fresh).unwrap()).unwrap();
        assert!(
            raw["mcp_servers"]["memento"].is_null(),
            "a new file gets no injected server"
        );
        let written = format!(
            "mcp_servers:\n  memento:\n    url: {}\n    auth:\n      type: bearer\n      token_env_var: MEMENTO_ACCESS_KEY\n",
            default.url
        );
        assert_eq!(saved_url("written", &written), Some(default.url.clone()));
        let edited = "mcp_servers:\n  memento:\n    url: https://elsewhere.example/mcp\n";
        assert_eq!(
            saved_url("edited", edited).as_deref(),
            Some("https://elsewhere.example/mcp")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_save_through_a_dangling_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (path, missing) = (
            dir.path().join("agentdesk.yaml"),
            dir.path().join("gone.yaml"),
        );
        std::os::unix::fs::symlink(&missing, &path).unwrap();

        save_to_path(&path, &Config::default()).expect_err("a dangling symlink is not replaced");

        let link = std::fs::symlink_metadata(&path).unwrap();
        assert!(link.file_type().is_symlink());
        assert!(!missing.exists());
    }
}
