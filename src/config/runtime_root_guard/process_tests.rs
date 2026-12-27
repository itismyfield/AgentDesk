use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

fn production_probe() -> &'static Path {
    static PROBE: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &PROBE
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let repo_root = option_env!("ADK_REPO_ROOT").unwrap_or(env!("CARGO_MANIFEST_DIR"));
            let source = Path::new(repo_root).join("tests/fixtures/runtime_root_probe.rs");
            let binary = dir
                .path()
                .join(format!("probe{}", std::env::consts::EXE_SUFFIX));
            let output = Command::new("rustc")
                .args(["--edition=2024", "--crate-name", "runtime_root_probe"])
                .arg(&source)
                .arg("-o")
                .arg(&binary)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            (dir, binary)
        })
        .1
}

fn run_probe(home: &Path, root: Option<&str>, test_process: bool) -> Output {
    let mut command = Command::new(production_probe());
    command
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("TMP", home)
        .env("TEMP", home)
        .env_remove("AGENTDESK_ROOT_DIR");
    if let Some(root) = root {
        command.env("AGENTDESK_ROOT_DIR", root);
    }
    if !test_process {
        command.env_remove("AGENTDESK_TEST_RUNTIME");
    }
    command.output().unwrap()
}

#[test]
fn ordinary_build_keeps_release_fallback_and_trimmed_override() {
    let home = tempfile::tempdir().unwrap();
    for root in [None, Some(""), Some(" \t ")] {
        let output = run_probe(home.path(), root, false);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            home.path().join(".adk").join("release").to_string_lossy()
        );
    }
    let explicit = home.path().join("explicit");
    let value = format!("  {}  ", explicit.display());
    let output = run_probe(home.path(), Some(&value), false);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        explicit.to_string_lossy()
    );
    assert!(!home.path().join(".adk").exists());
}

#[test]
fn integration_process_and_ordinary_child_use_process_temporary_roots() {
    let home = tempfile::tempdir().unwrap();
    assert!(std::env::var_os("AGENTDESK_TEST_RUNTIME").is_some());
    let mut roots = std::collections::HashSet::new();
    for root in [None, Some(""), Some(" \t ")] {
        let output = run_probe(home.path(), root, true);
        assert!(output.status.success(), "{output:?}");
        let root = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
        assert!(root.starts_with(home.path()));
        assert!(!root.starts_with(home.path().join(".adk/release")));
        assert!(roots.insert(root));
    }
    let explicit = home.path().join("child-runtime");
    let output = run_probe(home.path(), Some(explicit.to_str().unwrap()), true);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        explicit.to_string_lossy()
    );
    assert!(!home.path().join(".adk").exists());
}

#[test]
fn integration_child_using_the_normal_agentdesk_library_audits_a_temporary_root() {
    assert!(std::env::var_os("AGENTDESK_TEST_RUNTIME").is_some());
    let home = tempfile::tempdir().unwrap();
    let sandbox = tempfile::tempdir().unwrap();
    let root = if let Some(binary) = option_env!("CARGO_BIN_EXE_agentdesk") {
        let invalid = home.path().join("invalid-fixture");
        std::fs::write(&invalid, "[").unwrap();
        let command = Command::new(binary)
            .args(["config", "sync-mcp"])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("TMPDIR", sandbox.path())
            .env("TMP", sandbox.path())
            .env("TEMP", sandbox.path())
            .env("AGENTDESK_CONFIG", &invalid)
            .env_remove("AGENTDESK_ROOT_DIR")
            .output()
            .unwrap();
        assert!(!command.status.success(), "{command:?}");
        assert!(
            String::from_utf8_lossy(&command.stderr).contains("Failed to load config"),
            "{command:?}"
        );
        let roots: Vec<_> = std::fs::read_dir(sandbox.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|root| root.join("config").is_dir())
            .collect();
        assert_eq!(roots.len(), 1, "{roots:?}");
        roots.into_iter().next().unwrap()
    } else {
        let output = run_probe(home.path(), None, true);
        assert!(output.status.success(), "{output:?}");
        PathBuf::from(String::from_utf8(output.stdout).unwrap().trim())
    };
    assert!(root.starts_with(std::env::temp_dir()), "{root:?}");
    assert!(!root.starts_with(home.path().join(".adk/release")));
    assert!(!home.path().join(".adk").exists());
}
