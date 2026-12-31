use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::Value;

pub mod environment;
pub mod lifecycle;
mod slots;

const MARKER: &str = "AGENTDESK_TEST_MANIFEST";
static INSTANCE: OnceLock<Result<TestInstance, String>> = OnceLock::new();

#[derive(Debug)]
pub struct TestInstance {
    pub root: PathBuf,
    config_path: PathBuf,
    pub instance_id: String,
    #[cfg(unix)]
    pub(crate) channels: Vec<String>,
    #[cfg(unix)]
    pub(crate) move_return: bool,
    #[cfg(unix)]
    pub(crate) head: String,
    #[cfg(unix)]
    pub(crate) worktree: PathBuf,
    pub tmux: TestTmuxHost,
    pub core: TestCoreHost,
    environment: environment::Environment,
}

#[derive(Debug, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TestTmuxHost {
    pub socket: PathBuf,
    pub(crate) tmpdir: PathBuf,
    pub prefix: String,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TestCoreHost {
    pub socket: PathBuf,
    pub(crate) home: PathBuf,
    pub session: String,
    pub endpoint_key: String,
}

pub fn requested() -> bool {
    INSTANCE.get().is_some() || std::env::var_os(MARKER).is_some()
}

pub fn initialize() -> Result<(), String> {
    initialize_with_cli(|| false)
}

pub fn initialize_with_cli(is_cli: impl FnOnce() -> bool) -> Result<(), String> {
    if !requested() {
        return Ok(());
    }
    INSTANCE
        .get_or_init(|| {
            let env_path = |key| {
                std::env::var_os(key)
                    .map(PathBuf::from)
                    .ok_or_else(|| rejected("initialize.environment"))
            };
            let instance = load_instance_declaration(
                &env_path(MARKER)?,
                &env_path("AGENTDESK_ROOT_DIR")?,
                &env_path("AGENTDESK_CONFIG")?,
            )?;
            #[cfg(not(unix))]
            let _ = is_cli;
            #[cfg(unix)]
            {
                let required = &instance.environment.required;
                let differs = |key: &str| std::env::var(key).as_ref() != Ok(&required[key]);
                if (differs("HOME") || differs("PATH")) && is_cli() {
                    use std::os::unix::process::CommandExt;
                    let path = std::env::var("PATH").map_err(|_| rejected("environment.path"))?;
                    let mut entries = path.split(':');
                    let mut dirs = required["PATH"].split(':');
                    if dirs.all(|dir| entries.any(|p| p == dir)) {
                        let exe =
                            std::env::current_exe().map_err(|_| rejected("environment.exe"))?;
                        return Err(Command::new(exe)
                            .args(std::env::args_os().skip(1))
                            .env("HOME", &required["HOME"])
                            .env("PATH", &required["PATH"])
                            .exec()
                            .to_string());
                    }
                }
            }
            instance.environment.verify()?;
            crate::domain::provider::naming::install_test_prefix(&instance.tmux.prefix)?;
            Ok(instance)
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
}

pub fn current() -> Result<Option<&'static TestInstance>, String> {
    match INSTANCE.get() {
        Some(result) => result.as_ref().map(Some).map_err(Clone::clone),
        None if requested() => Err(rejected("current.uninitialized")),
        None => Ok(None),
    }
}

pub(crate) fn configure_reentry_command(command: &mut Command) -> Result<(), String> {
    environment::configure_child_command(command)?;
    if let Some(instance) = current()? {
        command
            .env(MARKER, instance.root.join("manifest.json"))
            .env("AGENTDESK_ROOT_DIR", &instance.root)
            .env("AGENTDESK_CONFIG", &instance.config_path);
    } else {
        command.env_remove("AGENTDESK_ROOT_DIR");
    }
    Ok(())
}

fn rejected(check: &'static str) -> String {
    const MESSAGE: &str = "test instance host declaration rejected";
    tracing::warn!(check, "{MESSAGE}");
    MESSAGE.to_owned()
}

fn require_exact_keys(value: &Value, keys: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
    })
}

fn json_text<'a>(value: &'a Value, key: &str, check: &'static str) -> Result<&'a str, String> {
    value[key].as_str().ok_or_else(|| rejected(check))
}

fn json_path(value: &Value, key: &str, check: &'static str) -> Result<PathBuf, String> {
    json_text(value, key, check).map(PathBuf::from)
}

fn lower_hex(value: &str, length: usize) -> bool {
    let digit = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    value.len() == length && value.bytes().all(digit)
}

#[cfg(unix)]
fn private_file(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.is_file()
        && metadata.mode() & 0o7777 == 0o600
        && metadata.uid() == unsafe { libc::geteuid() }
        && metadata.nlink() == 1
}

fn checked_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.components().any(|part| {
            !matches!(
                part,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
    {
        return Err(rejected("checked_path.syntax"));
    }
    let parts: Vec<_> = path.iter().collect();
    if parts
        .windows(2)
        .any(|pair| pair[0].eq_ignore_ascii_case(".adk") && pair[1].eq_ignore_ascii_case("release"))
    {
        return Err(rejected("checked_path.release"));
    }
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(rejected("checked_path.symlink"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(rejected("checked_path.metadata")),
        }
    }
    Ok(())
}

fn read_declaration(path: &Path) -> Result<Vec<u8>, String> {
    checked_path(path)?;
    if !std::fs::metadata(path)
        .map_err(|_| rejected("read_declaration.metadata"))?
        .is_file()
    {
        return Err(rejected("read_declaration.file_type"));
    }
    std::fs::read(path).map_err(|_| rejected("read_declaration.read"))
}

fn read_yaml(path: &Path) -> Result<Value, String> {
    serde_yaml::from_slice(&read_declaration(path)?).map_err(|_| rejected("read_yaml.parse"))
}

fn read_json(path: &Path) -> Result<Value, String> {
    serde_json::from_slice(&read_declaration(path)?).map_err(|_| rejected("read_json.parse"))
}

fn load_instance_declaration(
    path: &Path,
    root: &Path,
    config_path: &Path,
) -> Result<TestInstance, String> {
    checked_path(root)?;
    let home_path = crate::runtime_layout::config_file_path(root);
    if std::fs::canonicalize(root).map_err(|_| rejected("declaration.root_canonical"))? != root
        || path != root.join("manifest.json")
        || config_path != home_path
    {
        return Err(rejected("declaration.root_layout"));
    }
    let manifest = read_json(path)?;
    let keys = [
        "schema_version",
        "status",
        "live_ready",
        "instance_id",
        "root",
        "worktree",
        "head",
        "profile",
        "applied_env",
        "api",
        "postgres",
        "config_path",
        "execution_node_id",
        "hosts",
        "preferred_node_seed_required",
    ];
    let logins = ["claude_login", "codex_login"];
    if manifest.as_object().is_none_or(|object| {
        let declared = logins.iter().filter(|key| object.contains_key(**key));
        object.len() != keys.len() + declared.count()
            || keys.iter().any(|key| !object.contains_key(*key))
    }) || manifest["hosts"]
        .as_object()
        .is_none_or(|hosts| hosts.len() != 2)
    {
        return Err(rejected("declaration.schema"));
    }
    let id = json_text(&manifest, "instance_id", "declaration.instance_id")?;
    let head = json_text(&manifest, "head", "declaration.head")?;
    let worktree = Path::new(json_text(&manifest, "worktree", "declaration.worktree")?);
    checked_path(worktree)?;
    if !lower_hex(head, 40)
        || std::fs::canonicalize(worktree)
            .map_err(|_| rejected("declaration.worktree_canonical"))?
            != worktree
    {
        return Err(rejected("declaration.worktree_identity"));
    }
    if !uuid::Uuid::parse_str(id).is_ok_and(|id_value| id_value.hyphenated().to_string() == id)
        || root.file_name() != Some(std::ffi::OsStr::new(id))
        || manifest["root"] != root.to_string_lossy().as_ref()
        || manifest["config_path"] != home_path.to_string_lossy().as_ref()
        || manifest["schema_version"] != 1
        || manifest["execution_node_id"] != id
        || manifest["live_ready"] != false
        || manifest["status"] != "DECLARED"
    {
        return Err(rejected("declaration.identity"));
    }
    let tmux: TestTmuxHost = serde_json::from_value(manifest["hosts"]["tmux"].clone())
        .map_err(|_| rejected("declaration.tmux"))?;
    let core: TestCoreHost = serde_json::from_value(manifest["hosts"]["hc"].clone())
        .map_err(|_| rejected("declaration.hc"))?;
    if tmux.socket != root.join("runtime/tmux/socket")
        || tmux.tmpdir != root.join("runtime/tmux")
        || tmux.prefix != format!("AdkTest-{id}")
        || core.socket != root.join("runtime/hc/socket")
        || core.home != root.join("hc-home")
        || core.session != format!("adk-test-{id}")
        || core.endpoint_key != format!("test-{id}")
    {
        return Err(rejected("declaration.host_layout"));
    }
    for target in [&tmux.socket, &tmux.tmpdir, &core.socket, &core.home] {
        checked_path(target)?;
    }
    let mut receipt = manifest.as_object().cloned().unwrap_or_default();
    receipt.remove("profile");
    receipt.remove("config_path");
    for key in ["features", "bots", "channels"] {
        receipt.insert(
            key.into(),
            manifest["profile"]
                .get(key)
                .ok_or_else(|| rejected("declaration.profile_field"))?
                .clone(),
        );
    }
    let config = read_yaml(&home_path)?;
    if read_json(&root.join("receipt.json"))? != Value::Object(receipt)
        || config["cluster"]["instance_id"] != id
        || config["cluster"]["gateway_preferred_instance_id"] != id
    {
        return Err(rejected("declaration.receipt"));
    }
    let environment = environment::Environment::load(root, &manifest, &config)?;
    Ok(TestInstance {
        root: root.into(),
        config_path: config_path.into(),
        instance_id: id.into(),
        #[cfg(unix)]
        move_return: manifest["profile"]["features"]["move_phase"] == "return",
        #[cfg(unix)]
        channels: serde_json::from_value(manifest["profile"]["channels"].clone())
            .map_err(|_| rejected("declaration.channels"))?,
        #[cfg(unix)]
        head: head.into(),
        #[cfg(unix)]
        worktree: worktree.into(),
        tmux,
        core,
        environment,
    })
}

#[cfg(unix)]
impl TestInstance {
    fn verify_run_declaration(&self) -> Result<(), String> {
        self.environment.verify()?;
        for path in [
            self.root.join("manifest.json"),
            self.root.join("receipt.json"),
        ] {
            let declaration = read_json(&path)?;
            if declaration["head"] != self.head
                || declaration["worktree"] != self.worktree.to_string_lossy().as_ref()
                || declaration["instance_id"] != self.instance_id
                || declaration["root"] != self.root.to_string_lossy().as_ref()
            {
                return Err(rejected("verify_run_declaration.identity"));
            }
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn configure_tmux_command_for_test(command: &mut Command) -> io::Result<()> {
    configure_tmux_command(command)
}

pub(crate) fn configure_tmux_command(command: &mut Command) -> io::Result<()> {
    if let Some(instance) = current().map_err(io::Error::other)? {
        environment::validate_path(&instance.root).map_err(io::Error::other)?;
        command
            .env(
                "AGENTDESK_TEST_MANIFEST",
                instance.root.join("manifest.json"),
            )
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env("TMUX_TMPDIR", &instance.tmux.tmpdir)
            .arg("-S")
            .arg(&instance.tmux.socket);
    }
    Ok(())
}

pub(crate) fn validate_tmux_target(target: &str) -> io::Result<()> {
    if let Some(instance) = current().map_err(io::Error::other)?
        && ((target != instance.tmux.prefix
            && !target.starts_with(&format!("{}-", instance.tmux.prefix)))
            || !target
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '-' || ch == '_'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            rejected("validate_tmux_target.namespace"),
        ));
    }
    Ok(())
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub const MARKER_FOR_TEST: &str = MARKER;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn read_json_for_test(path: &Path) -> Result<Value, String> {
    read_json(path)
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn load_instance_declaration_for_test(
    path: &Path,
    root: &Path,
    config_path: &Path,
) -> Result<TestInstance, String> {
    load_instance_declaration(path, root, config_path)
}

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "test_instance/host_scope_tests.rs"]
pub mod tests;

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "test_instance/login_test_support.rs"]
pub mod login_test_support;

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "test_instance/test_support.rs"]
pub mod test_support;
