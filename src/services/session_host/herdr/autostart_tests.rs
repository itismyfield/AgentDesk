//! The refusals an absent default socket meets before any binary runs, through `assess` and the
//! `ensure` entry, in a temporary HOME; no herdr is involved.

use super::spawn::{Context, Ensured, ensure, ensure_at, scoped_context};
use super::*;

struct Home {
    _dir: tempfile::TempDir,
    home: PathBuf,
}

impl Home {
    fn new(config: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join(".config/herdr/sessions/work")).unwrap();
        if let Some(config) = config {
            std::fs::write(home.join(".config/herdr/config.toml"), config).unwrap();
        }
        Self { _dir: dir, home }
    }

    fn socket(&self) -> PathBuf {
        self.home.join(".config/herdr/herdr.sock")
    }

    /// No binary can be found: every install dir this host has is excluded.
    fn env(&self) -> Environment {
        Environment {
            home: Some(self.home.clone()),
            path: None,
            excluded: vec![
                self.home.clone(),
                "/opt/homebrew".into(),
                "/usr/local".into(),
            ],
        }
    }

    fn tree(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = walk(&self.home);
        paths.sort();
        paths
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            let mut below = if path.is_dir() {
                walk(&path)
            } else {
                Vec::new()
            };
            below.push(path);
            below
        })
        .collect()
}

const FALSE: &str = "[session]\nresume_agents_on_restore = false\n";

fn context(home: &Home, records: Option<PathBuf>) -> Context {
    Context {
        env: home.env(),
        local_node: Some("node".into()),
        records,
        grace_rounds: 0,
        lock_wait: std::time::Duration::from_millis(200),
        ready_wait: std::time::Duration::from_millis(200),
        supported: true,
    }
}

fn launch(socket: &Path, node: &str) -> crate::services::herdr_launch::HerdrLaunchEndpoint {
    crate::services::herdr_launch::HerdrLaunchEndpoint {
        execution_node: node.into(),
        config_key: "user".into(),
        socket_addr: socket.display().to_string(),
        herdr_session: "default".into(),
    }
}

#[tokio::test]
async fn ensure_refuses_another_node_and_a_non_default_socket_before_any_reading() {
    let home = Home::new(Some(FALSE));
    let records = home.home.join("records");
    let _scoped = scoped_context(&home.socket(), context(&home, Some(records.clone())));
    let before = home.tree();
    assert_eq!(
        ensure(&launch(&home.socket(), "elsewhere")).await,
        Ensured::Refused("remote")
    );
    let named = home.home.join(".config/herdr/sessions/work/herdr.sock");
    assert_eq!(
        ensure_at(&named, &context(&home, Some(records.clone()))).await,
        Ensured::Refused("socket_not_default")
    );
    assert_eq!(home.tree(), before, "neither wrote anything");
    assert_eq!(last(&home.socket()).unwrap()["reason"], "remote");
}

#[tokio::test(start_paused = true)]
async fn held_in_process_socket_gate_times_out_without_starting_or_unlocking() {
    let home = Home::new(Some(FALSE));
    let socket = home.socket();
    let records = home.home.join("records");
    let context = context(&home, Some(records.clone()));
    let gate = spawn::socket_gate(&socket);
    let held = gate.clone().lock_owned().await;
    let now = tokio::time::Instant::now();
    assert_eq!(
        spawn::ensure_at(&socket, &context).await,
        Ensured::Refused("lock_timeout")
    );
    assert_eq!(now.elapsed(), context.lock_wait);
    assert!(!records.exists());
    assert!(gate.try_lock().is_err());
    drop(held);
    assert!(gate.try_lock().is_ok());
}
