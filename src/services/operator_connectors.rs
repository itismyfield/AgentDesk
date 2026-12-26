use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const OBSIDIAN_AGENT_PROMPTS_CONNECTOR: &str = "obsidian_agent_prompts";
pub const OBSIDIAN_SKILL_ROOT_CONNECTOR: &str = "obsidian_skill_root";

enum_labels!(
    #[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum OptionalConnectorState {
        Ready => "ready",
        Skipped => "skipped",
        MissingConfig => "missing_config",
        MissingPath => "missing_path",
        MissingProvider => "missing_provider",
        InvalidConfig => "invalid_config",
    }
    pub fn as_str(self) -> &'static str
);

impl OptionalConnectorState {
    pub fn needs_operator_setup(self) -> bool {
        matches!(
            self,
            Self::MissingPath | Self::MissingProvider | Self::InvalidConfig
        )
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Serialize)]
pub struct OptionalConnectorStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub state: OptionalConnectorState,
    pub optional: bool,
    pub env_var: &'static str,
    pub source: Option<String>,
    pub reason: Option<&'static str>,
    pub skill_count: Option<usize>,
    pub broken_links: Vec<String>,
    pub detail: String,
    pub setup_actions: Vec<String>,
    pub capabilities: Vec<&'static str>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Serialize)]
pub struct OptionalConnectorSummary {
    pub ready: usize,
    pub skipped: usize,
    pub missing_config: usize,
    pub missing_path: usize,
    pub missing_provider: usize,
    pub invalid_config: usize,
    pub invalid: usize,
    pub total: usize,
    pub core_runtime_blocking: bool,
}

impl OptionalConnectorSummary {
    pub fn from_statuses(statuses: &[OptionalConnectorStatus]) -> Self {
        let mut summary = Self {
            ready: 0,
            skipped: 0,
            missing_config: 0,
            missing_path: 0,
            missing_provider: 0,
            invalid_config: 0,
            invalid: 0,
            total: statuses.len(),
            core_runtime_blocking: false,
        };
        for status in statuses {
            match status.state {
                OptionalConnectorState::Ready => summary.ready += 1,
                OptionalConnectorState::Skipped => summary.skipped += 1,
                OptionalConnectorState::MissingConfig => summary.missing_config += 1,
                OptionalConnectorState::MissingPath => summary.missing_path += 1,
                OptionalConnectorState::MissingProvider => summary.missing_provider += 1,
                OptionalConnectorState::InvalidConfig => summary.invalid_config += 1,
            }
            if status.state.needs_operator_setup() {
                summary.invalid += 1;
            }
        }
        summary
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Serialize)]
pub struct OptionalConnectorsResponse {
    pub connectors: Vec<OptionalConnectorStatus>,
    pub summary: OptionalConnectorSummary,
}

impl OptionalConnectorsResponse {
    pub fn current() -> Self {
        let connectors = vec![
            obsidian_agent_prompts_status(),
            linked_skills(dirs::home_dir()),
        ];
        let summary = OptionalConnectorSummary::from_statuses(&connectors);
        Self {
            connectors,
            summary,
        }
    }
}

pub fn optional_connector_statuses() -> Vec<OptionalConnectorStatus> {
    vec![
        obsidian_agent_prompts_status(),
        obsidian_skill_root_status(),
    ]
}

pub fn optional_connector_status_by_id(id: &str) -> Option<OptionalConnectorStatus> {
    optional_connector_statuses().into_iter().find(|status| {
        status.id == id
            || status
                .capabilities
                .iter()
                .any(|capability| *capability == id)
    })
}

pub fn skill_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() && path.file_name().and_then(|name| name.to_str()) == Some("SKILL.md") {
        return Some(path.to_path_buf());
    }
    let candidate = path.join("SKILL.md");
    candidate.is_file().then_some(candidate)
}

fn linked_skills(home: Option<PathBuf>) -> OptionalConnectorStatus {
    use crate::runtime_layout::skill_sync::provider_target_dir;
    let mut files = BTreeSet::new();
    let mut folders = BTreeSet::new();
    let mut broken = BTreeSet::new();
    let mut unreadable = home.is_none();
    if let Some(home) = home {
        let roots = ["claude", "codex", "antigravity"].map(|id| provider_target_dir(id, &home));
        for root in roots.into_iter().chain([home.join(".claude/skills")]) {
            let entries = std::fs::read_dir(root).inspect_err(|err| {
                unreadable |= err.kind() != std::io::ErrorKind::NotFound;
            });
            for entry in entries.into_iter().flatten().flatten() {
                let path = entry.path();
                if !path.is_symlink() {
                    continue;
                }
                if let Ok(target) = path.canonicalize()
                    && let Some(file) = skill_file(&target)
                    && let Some(folder) = file.parent().and_then(Path::parent)
                {
                    folders.insert(folder.display().to_string());
                    files.insert(file);
                } else {
                    broken.insert(entry.file_name().to_string_lossy().into_owned());
                }
            }
        }
    }
    let mut status = skill_connector();
    status.skill_count = Some(files.len());
    status.broken_links = broken.into_iter().collect();
    if !files.is_empty() {
        status.state = OptionalConnectorState::Ready;
        status.source = Some(Vec::from_iter(folders).join(", "));
    } else if unreadable {
        status.state = OptionalConnectorState::InvalidConfig;
    }
    status
}

fn skill_connector() -> OptionalConnectorStatus {
    OptionalConnectorStatus::new(OBSIDIAN_SKILL_ROOT_CONNECTOR, "Obsidian skill root")
}

fn obsidian_agent_prompts_status() -> OptionalConnectorStatus {
    OptionalConnectorStatus::new(OBSIDIAN_AGENT_PROMPTS_CONNECTOR, "Obsidian agent prompts").with_env_dir(
        "AGENTDESK_OBSIDIAN_AGENTS_SRC",
        "Set AGENTDESK_OBSIDIAN_AGENTS_SRC to an existing prompts directory, or run scripts/operator-init-portable.py --with-obsidian-stubs to create starter directories.",
    )
}

fn obsidian_skill_root_status() -> OptionalConnectorStatus {
    skill_connector().with_env_dir(
        "AGENTDESK_OBSIDIAN_SKILL_ROOT",
        "Set AGENTDESK_OBSIDIAN_SKILL_ROOT to an existing skill directory containing at least one <skill>/SKILL.md, or run scripts/operator-init-portable.py --with-obsidian-stubs before syncing real skills.",
    )
}

impl OptionalConnectorStatus {
    fn new(id: &'static str, name: &'static str) -> Self {
        Self {
            id,
            name,
            state: OptionalConnectorState::MissingConfig,
            optional: true,
            env_var: "",
            source: None,
            reason: None,
            skill_count: None,
            broken_links: Vec::new(),
            detail: String::new(),
            setup_actions: Vec::new(),
            capabilities: vec![id],
        }
    }

    fn with_env_dir(mut self, env: &'static str, hint: &str) -> Self {
        self.env_var = env;
        let Some(source) = std::env::var_os(env)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        else {
            self.reason = Some("missing_config");
            self.detail = "state=missing_config reason=missing_config; core runtime does not require this connector".into();
            self.setup_actions.push(hint.into());
            return self;
        };
        let path = source.display();
        self.source = Some(path.to_string());
        if !source.is_dir() {
            self.state = OptionalConnectorState::MissingPath;
            self.reason = Some("missing_path");
            self.detail = format!("state=missing_path source={path} reason=missing_path");
            self.setup_actions = vec![
                format!("Create the configured directory: {path}"),
                format!("Unset {env} or point it at an existing directory."),
            ];
        } else if self.id == OBSIDIAN_SKILL_ROOT_CONNECTOR
            && !std::fs::read_dir(&source)
                .into_iter()
                .flatten()
                .flatten()
                .any(|entry| entry.path().join("SKILL.md").is_file())
        {
            self.state = OptionalConnectorState::InvalidConfig;
            self.reason = Some("missing_skill_files");
            self.detail = format!("state=invalid_config source={path} reason=missing_skill_files");
            self.setup_actions.push(format!(
                "Add at least one skill directory containing SKILL.md under {path}."
            ));
        } else {
            self.state = OptionalConnectorState::Ready;
            self.detail = format!("state=ready source={path}");
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OptionalConnectorState, OptionalConnectorSummary, optional_connector_status_by_id,
        optional_connector_statuses,
    };
    fn with_connector_env<F>(f: F)
    where
        F: FnOnce(),
    {
        let _guard = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let _saved = CONNECTOR_ENV_KEYS
            .map(crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock);
        f();
    }
    const CONNECTOR_ENV_KEYS: [&str; 7] = [
        "HOME",
        "USERPROFILE",
        "OBSIDIAN_VAULT_ROOT",
        "OBSIDIAN_REMOTE_VAULT_ROOT",
        "AGENTDESK_OBSIDIAN_AGENTS_SRC",
        "AGENTDESK_OBSIDIAN_SKILL_ROOT",
        "AGENTDESK_ROOT_DIR",
    ];

    fn connector_checkpoint(
        home: &std::path::Path,
        root: &std::path::Path,
        sources: Option<(&std::path::Path, &std::path::Path)>,
    ) {
        let expected = CONNECTOR_ENV_KEYS.map(|key| {
            (
                key,
                match key {
                    "HOME" | "USERPROFILE" => Some(home.as_os_str()),
                    "AGENTDESK_ROOT_DIR" => Some(root.as_os_str()),
                    "AGENTDESK_OBSIDIAN_AGENTS_SRC" => {
                        sources.map(|(agents, _)| agents.as_os_str())
                    }
                    "AGENTDESK_OBSIDIAN_SKILL_ROOT" => {
                        sources.map(|(_, skills)| skills.as_os_str())
                    }
                    _ => None,
                },
            )
        });
        crate::config::test_env::panic_probe::checkpoint_values(&expected);
    }

    #[cfg(unix)]
    #[test]
    fn settings_count_distinct_linked_skills_and_name_broken_links() {
        use std::{fs, os::unix::fs::symlink};
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let status = || super::linked_skills(Some(home.into()));
        assert_eq!(
            super::linked_skills(None).state,
            OptionalConnectorState::InvalidConfig
        );
        let vault = home.join("vault");
        for dir in ["vault/demo", "vault/other", ".claude/skills/local"] {
            fs::create_dir_all(home.join(dir)).unwrap();
            fs::write(home.join(dir).join("SKILL.md"), "# Skill").unwrap();
        }
        assert_eq!(status().state, OptionalConnectorState::MissingConfig);
        for (link, target) in [
            (".claude/skills/demo", "../../vault/demo"),
            (".claude/commands/demo.md", "../../vault/demo/SKILL.md"),
            (".codex/skills/demo", "../../vault/demo"),
            (".agents/skills/other", "../../vault/other"),
            (".claude/skills/gone", "absent"),
        ] {
            let path = home.join(link);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(target, path).unwrap();
        }
        let result = status();
        let source = vault.canonicalize().unwrap().display().to_string();
        assert_eq!(result.state, OptionalConnectorState::Ready);
        assert_eq!(result.skill_count, Some(2));
        assert_eq!(result.source, Some(source));
        assert_eq!(result.broken_links, ["gone"]);
    }

    #[test]
    fn obsidian_skill_root_connector_checks_skill_layout() {
        use super::OBSIDIAN_SKILL_ROOT_CONNECTOR;
        use crate::config::TestEnvVarGuard;
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let empty = temp.path().join("empty");
        let nested = temp.path().join("nested");
        let direct = temp.path().join("direct");
        let skill_file = direct.join("skill/SKILL.md");
        fs::create_dir(&empty).unwrap();
        fs::create_dir_all(nested.join("group/skill")).unwrap();
        fs::write(nested.join("group/skill/SKILL.md"), "# Nested skill").unwrap();
        fs::create_dir_all(skill_file.parent().unwrap()).unwrap();
        fs::write(&skill_file, "# Direct skill").unwrap();

        #[cfg(unix)]
        let linked = {
            let linked = temp.path().join("linked");
            let target = temp.path().join("linked-target");
            fs::create_dir(&linked).unwrap();
            fs::create_dir(&target).unwrap();
            std::os::unix::fs::symlink(&target, linked.join("skill")).unwrap();
            std::os::unix::fs::symlink(&skill_file, target.join("SKILL.md")).unwrap();
            linked
        };

        for (root, expected) in [
            (skill_file, OptionalConnectorState::MissingPath),
            (empty, OptionalConnectorState::InvalidConfig),
            (nested, OptionalConnectorState::InvalidConfig),
            (direct, OptionalConnectorState::Ready),
            #[cfg(unix)]
            (linked, OptionalConnectorState::Ready),
        ] {
            let _root = TestEnvVarGuard::set_path("AGENTDESK_OBSIDIAN_SKILL_ROOT", &root);
            let status = optional_connector_status_by_id(OBSIDIAN_SKILL_ROOT_CONNECTOR).unwrap();
            assert_eq!(status.state, expected, "{}", root.display());
        }
    }

    #[test]
    fn connector_lookup_resolves_known_connector() {
        let status = optional_connector_status_by_id("obsidian_skill_root")
            .expect("known connector should resolve");
        assert_eq!(status.id, "obsidian_skill_root");
    }

    #[test]
    fn connector_state_labels_are_api_stable() {
        assert_eq!(OptionalConnectorState::Ready.as_str(), "ready");
        assert_eq!(OptionalConnectorState::Skipped.as_str(), "skipped");
        assert_eq!(
            OptionalConnectorState::MissingConfig.as_str(),
            "missing_config"
        );
        assert_eq!(OptionalConnectorState::MissingPath.as_str(), "missing_path");
        assert_eq!(
            OptionalConnectorState::MissingProvider.as_str(),
            "missing_provider"
        );
        assert_eq!(
            OptionalConnectorState::InvalidConfig.as_str(),
            "invalid_config"
        );
    }

    #[test]
    fn implicit_missing_connector_reports_missing_config() {
        with_connector_env(|| {
            let temp = tempfile::tempdir().unwrap();
            let profile = tempfile::tempdir().unwrap();
            unsafe {
                std::env::set_var("HOME", temp.path());
                std::env::set_var("USERPROFILE", profile.path());
                std::env::set_var("AGENTDESK_ROOT_DIR", temp.path());
                std::env::remove_var("OBSIDIAN_VAULT_ROOT");
                std::env::remove_var("OBSIDIAN_REMOTE_VAULT_ROOT");
                std::env::remove_var("AGENTDESK_OBSIDIAN_AGENTS_SRC");
                std::env::remove_var("AGENTDESK_OBSIDIAN_SKILL_ROOT");
            }

            let statuses = optional_connector_statuses();
            assert!(
                statuses
                    .iter()
                    .all(|status| status.state == OptionalConnectorState::MissingConfig)
            );
            let summary = OptionalConnectorSummary::from_statuses(&statuses);
            assert_eq!(summary.missing_config, statuses.len());
            assert_eq!(summary.skipped, 0);
            assert_eq!(summary.invalid, 0);

            let _empty_home = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "HOME",
                std::ffi::OsStr::new(""),
            );
        });
    }

    #[test]
    fn explicit_missing_connector_reports_missing_path() {
        with_connector_env(|| {
            let temp = tempfile::tempdir().unwrap();
            let missing = temp.path().join("missing-agents");
            unsafe {
                std::env::set_var("HOME", temp.path());
                std::env::set_var("USERPROFILE", temp.path());
                std::env::set_var("AGENTDESK_OBSIDIAN_AGENTS_SRC", &missing);
                std::env::remove_var("OBSIDIAN_VAULT_ROOT");
                std::env::remove_var("OBSIDIAN_REMOTE_VAULT_ROOT");
                std::env::remove_var("AGENTDESK_OBSIDIAN_SKILL_ROOT");
            }

            let status = optional_connector_status_by_id("obsidian_agent_prompts").unwrap();
            assert_eq!(status.state, OptionalConnectorState::MissingPath);
            assert_eq!(status.reason, Some("missing_path"));
            let summary = OptionalConnectorSummary::from_statuses(&[status]);
            assert_eq!(summary.missing_path, 1);
            assert_eq!(summary.invalid, 1);
        });
    }

    #[test]
    fn implicit_runtime_stubs_do_not_configure_optional_connectors() {
        with_connector_env(|| {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().join("home");
            let root = temp.path().join("release");
            let remote = root.join("ObsidianVault").join("RemoteVault");
            std::fs::create_dir_all(remote.join("adk-config").join("agents")).unwrap();
            let skill_root = remote.join("99_Skills");
            std::fs::create_dir_all(skill_root.join("sample-skill")).unwrap();
            std::fs::write(
                skill_root.join("sample-skill").join("SKILL.md"),
                "# Sample skill\n",
            )
            .unwrap();
            unsafe {
                std::env::set_var("HOME", &home);
                std::env::set_var("USERPROFILE", &home);
                std::env::set_var("AGENTDESK_ROOT_DIR", &root);
                std::env::remove_var("OBSIDIAN_VAULT_ROOT");
                std::env::remove_var("OBSIDIAN_REMOTE_VAULT_ROOT");
                std::env::remove_var("AGENTDESK_OBSIDIAN_AGENTS_SRC");
                std::env::remove_var("AGENTDESK_OBSIDIAN_SKILL_ROOT");
            }
            connector_checkpoint(&home, &root, None);
            for status in optional_connector_statuses() {
                assert_eq!(status.state, OptionalConnectorState::MissingConfig);
                assert!(status.source.is_none());
            }
        });
    }

    #[test]
    fn connector_runtime_stubs_restores_env_after_panic_present() {
        crate::config::test_env::panic_probe::assert_restores_on_return_and_panic(
            &CONNECTOR_ENV_KEYS,
            true,
            implicit_runtime_stubs_do_not_configure_optional_connectors,
        );
    }

    #[test]
    fn connector_runtime_stubs_restores_env_after_panic_absent() {
        crate::config::test_env::panic_probe::assert_restores_on_return_and_panic(
            &CONNECTOR_ENV_KEYS,
            false,
            implicit_runtime_stubs_do_not_configure_optional_connectors,
        );
    }

    #[test]
    fn empty_obsidian_skill_stub_requires_real_skill_content() {
        with_connector_env(|| {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().join("home");
            let root = temp.path().join("release");
            let agents = root.join("connector-fixtures/agents");
            let skills = root.join("connector-fixtures/skills");
            std::fs::create_dir_all(&agents).unwrap();
            std::fs::create_dir_all(&skills).unwrap();
            unsafe {
                std::env::set_var("HOME", &home);
                std::env::set_var("USERPROFILE", &home);
                std::env::set_var("AGENTDESK_ROOT_DIR", &root);
                std::env::remove_var("OBSIDIAN_VAULT_ROOT");
                std::env::remove_var("OBSIDIAN_REMOTE_VAULT_ROOT");
                std::env::set_var("AGENTDESK_OBSIDIAN_AGENTS_SRC", &agents);
                std::env::set_var("AGENTDESK_OBSIDIAN_SKILL_ROOT", &skills);
            }
            connector_checkpoint(&home, &root, Some((&agents, &skills)));

            let prompts = optional_connector_status_by_id("obsidian_agent_prompts").unwrap();
            let skills = optional_connector_status_by_id("obsidian_skill_root").unwrap();

            assert_eq!(prompts.state, OptionalConnectorState::Ready);
            assert_eq!(skills.state, OptionalConnectorState::InvalidConfig);
            assert_eq!(skills.reason, Some("missing_skill_files"));
        });
    }

    #[test]
    fn connector_skill_content_restores_env_after_panic_present() {
        crate::config::test_env::panic_probe::assert_restores_on_return_and_panic(
            &CONNECTOR_ENV_KEYS,
            true,
            empty_obsidian_skill_stub_requires_real_skill_content,
        );
    }

    #[test]
    fn connector_skill_content_restores_env_after_panic_absent() {
        crate::config::test_env::panic_probe::assert_restores_on_return_and_panic(
            &CONNECTOR_ENV_KEYS,
            false,
            empty_obsidian_skill_stub_requires_real_skill_content,
        );
    }
}
