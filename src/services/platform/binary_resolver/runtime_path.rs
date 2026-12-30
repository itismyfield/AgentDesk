use super::*;

static PREPARED_RUNTIME_PATH: OnceLock<OsString> = OnceLock::new();

pub fn prepared_runtime_path() -> Option<&'static OsStr> {
    if crate::config::test_instance::requested() {
        return crate::config::test_instance::environment::runtime_path()
            .ok()
            .flatten()
            .map(OsStr::new);
    }
    PREPARED_RUNTIME_PATH.get().map(OsString::as_os_str)
}

pub(super) fn with_wsl_node(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let node = std::env::var_os("AGENTDESK_WSL_NODE_BIN")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    unique_paths(node.into_iter().chain(paths))
}

pub(super) fn runtime_path_entries() -> Vec<PathBuf> {
    if crate::config::test_instance::requested() {
        return crate::config::test_instance::environment::runtime_path()
            .ok()
            .flatten()
            .map(|path| std::env::split_paths(path).collect())
            .unwrap_or_default();
    }
    let search_paths = [std::env::var_os("PATH"), resolve_login_shell_path_os()];
    let split = search_paths
        .iter()
        .flatten()
        .filter(|value| !os_value_is_empty(value))
        .flat_map(std::env::split_paths);
    let entries = with_wsl_node(split.chain(standard_fallback_dirs()));

    if let Some(path) = join_paths_lossy(entries.clone()) {
        let _ = PREPARED_RUNTIME_PATH.set(path);
    }
    entries
}

#[cfg(not(windows))]
pub(super) fn default_git_binary() -> OsString {
    #[cfg(target_os = "macos")]
    if let Some(path) = std::env::var_os("PATH") {
        let mut dirs = std::env::split_paths(&path).take_while(|dir| dir.is_absolute());
        if let Some(git) = dirs.find_map(|dir| which::which(dir.join("git")).ok()) {
            return git.into_os_string();
        }
    }
    "git".into()
}

pub fn runtime_command(program: impl AsRef<OsStr>) -> std::io::Result<Command> {
    let path = merged_runtime_path().map(OsString::from);
    if crate::config::test_instance::requested() && path.is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "test instance runtime PATH rejected",
        ));
    }
    command_with_path(program.as_ref(), path.as_deref())
}

pub fn command_with_path(program: &OsStr, path: Option<&OsStr>) -> std::io::Result<Command> {
    let mut command = Command::new(spawn_program(program, path)?);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    Ok(command)
}

#[cfg(unix)]
fn spawn_program(program: &OsStr, path: Option<&OsStr>) -> std::io::Result<OsString> {
    use std::os::unix::ffi::OsStrExt;

    let Some(path) = path else {
        return Ok(program.to_os_string());
    };
    if program.as_bytes().contains(&b'/') {
        return Ok(std::path::absolute(program)?.into_os_string());
    }
    let Some(resolved) =
        resolve_in_paths(program, Some(path.to_os_string()), &current_dir_fallback())
    else {
        let present = std::env::split_paths(path).any(|dir| dir.join(program).exists());
        return Err(std::io::Error::new(
            if present {
                std::io::ErrorKind::PermissionDenied
            } else {
                std::io::ErrorKind::NotFound
            },
            format!(
                "{} has no runnable match on the runtime PATH",
                program.to_string_lossy()
            ),
        ));
    };
    Ok(std::path::absolute(resolved)?.into_os_string())
}

#[cfg(not(unix))]
fn spawn_program(program: &OsStr, _path: Option<&OsStr>) -> std::io::Result<OsString> {
    Ok(program.to_os_string())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[cfg(target_os = "macos")]
    #[test]
    fn missing_path_entries_do_not_spawn_extra_git_children() {
        use std::os::unix::fs::symlink;
        const CHILD: &str = "ADK_TEST_GIT_SPAWN_DIR";
        let Some(bin) = std::env::var_os(CHILD) else {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let path =
                std::env::join_paths([root.join("a"), root.join("b"), root.to_owned()]).unwrap();
            let thread = std::thread::current();
            let mut test = Command::new(std::env::current_exe().unwrap());
            test.args(["--exact", thread.name().unwrap()])
                .env_remove("AGENTDESK_TEST_GIT")
                .env_remove("AGENTDESK_GIT")
                .env(CHILD, root)
                .env("PATH", path);
            for _ in 0..2 {
                let output = test.output().unwrap();
                let log = String::from_utf8_lossy(&output.stdout);
                assert!(output.status.success() && log.contains("1 passed"), "{log}");
            }
            return;
        };
        let bin = PathBuf::from(bin);
        if bin.join("a").exists() {
            assert!(git_command().status().unwrap().success());
            return;
        }
        let git = bin.join("git");
        symlink("/usr/bin/true", &git).unwrap();
        let mut children = u32::MAX;
        for _ in 0..5 {
            let mut marker = Command::new("/usr/bin/true").spawn().unwrap();
            let mut child = git_command().spawn().unwrap();
            assert!(marker.wait().unwrap().success());
            assert!(child.wait().unwrap().success());
            children = children.min(child.id().wrapping_sub(marker.id()));
        }
        assert_eq!(children, 1);
        std::fs::create_dir(bin.join("a")).unwrap();
        symlink("/usr/bin/true", bin.join("a/git")).unwrap();
        std::fs::remove_file(&git).unwrap();
        assert_eq!(
            git_command().status().unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        symlink("/usr/bin/false", &git).unwrap();
        assert_eq!(git_command().status().unwrap().code(), Some(1));
    }

    fn command_path_env(command: &Command) -> Option<&OsStr> {
        command
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .and_then(|(_, value)| value)
    }

    #[test]
    fn command_with_path_spawns_only_absolute_programs_and_keeps_path() {
        let bin = tempfile::TempDir::new().expect("temp dir");
        let tool = bin.path().join("adk-runtime-path-probe");
        std::fs::write(&tool, "#!/bin/sh\nexit 0\n").expect("write stub");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let path = bin.path().as_os_str().to_os_string();

        let command =
            command_with_path(OsStr::new("adk-runtime-path-probe"), Some(&path)).expect("resolved");
        assert_eq!(command.get_program(), tool.as_os_str());
        assert!(Path::new(command.get_program()).is_absolute());
        assert_eq!(command_path_env(&command), Some(path.as_os_str()));

        let missing = command_with_path(OsStr::new("adk-runtime-path-missing"), Some(&path))
            .expect_err("an unresolved bare name must not yield a spawnable command");
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);

        let cwd = std::env::current_dir().expect("cwd");
        let relative: PathBuf = cwd
            .components()
            .skip(1)
            .map(|_| Path::new(".."))
            .chain(
                bin.path()
                    .components()
                    .skip(1)
                    .map(|part| Path::new(part.as_os_str())),
            )
            .collect();
        let relative_path = relative.as_os_str().to_os_string();
        let command = command_with_path(OsStr::new("adk-runtime-path-probe"), Some(&relative_path))
            .expect("resolved from a relative entry");
        assert_eq!(
            command.get_program(),
            cwd.join(&relative)
                .join("adk-runtime-path-probe")
                .as_os_str()
        );
        assert!(Path::new(command.get_program()).is_absolute());
        assert_eq!(command_path_env(&command), Some(relative_path.as_os_str()));

        let command = command_with_path(OsStr::new("./adk-probe-dir/tool"), Some(&path))
            .expect("relative program");
        assert_eq!(
            command.get_program(),
            cwd.join("adk-probe-dir/tool").as_os_str()
        );
    }
}
