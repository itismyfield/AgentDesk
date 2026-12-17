use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;

use super::*;
use crate::services::session_host::autostart::spawn::{Context, Ensured, ensure_at};

const HELPER: &str =
    "services::session_host::herdr::autostart::real_tests::spawn::t7638_helper_ensure";

fn context(home: &Path, records: PathBuf) -> Context {
    Context {
        env: Environment {
            home: Some(home.to_path_buf()),
            path: Some(format!("{}:/usr/bin:/bin", home.join(".local/bin").display()).into()),
            excluded: vec![home.join(".adk")],
        },
        local_node: Some("node".into()),
        records: Some(records),
        grace_rounds: 0,
        lock_wait: Duration::from_secs(15),
        ready_wait: Duration::from_secs(10),
        supported: true,
    }
}

fn helper(home: &Home) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HELPER])
        .args(["--ignored", "--nocapture", "--test-threads=1"])
        .env("ADK_T7638_HELPER_HOME", &home.home)
        .env("ADK_T7638_HELPER_RECORDS", home.records())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap()
}

async fn demand(socket: &Path, context: &Context) {
    let outcome = ensure_at(socket, context).await;
    assert!(
        matches!(outcome, Ensured::Started(_) | Ensured::Present),
        "{outcome:?}"
    );
}

#[tokio::test]
#[ignore = "helper process of the autostart real tests; runs only with ADK_T7638_HELPER_HOME"]
async fn t7638_helper_ensure() {
    let Some(home) = std::env::var_os("ADK_T7638_HELPER_HOME").map(PathBuf::from) else {
        return;
    };
    let records = PathBuf::from(std::env::var_os("ADK_T7638_HELPER_RECORDS").unwrap());
    let context = context(&home, records);
    println!("HELPER_READY");
    std::io::stdout().flush().unwrap();
    let mut go = String::new();
    std::io::stdin().read_line(&mut go).unwrap();
    assert_eq!(go, "go\n");
    demand(&home.join(".config/herdr/herdr.sock"), &context).await;
}

#[tokio::test]
#[ignore = "needs ADK_TEST_HERDR_BIN: a protocol-22 herdr run in an isolated HOME"]
async fn t7638_concurrent_demands_in_and_across_processes_start_one_server() {
    let mut home = Home::new(FALSE);
    std::fs::create_dir_all(home.records()).unwrap();
    for _ in 0..2 {
        let child = helper(&home);
        home.others.push(child);
    }
    for child in &mut home.others {
        let output = BufReader::new(child.stdout.as_mut().unwrap());
        assert!(
            output
                .lines()
                .any(|line| line.unwrap().ends_with("HELPER_READY"))
        );
    }
    let socket = home.socket();
    let context = context(&home.home, home.records());
    for child in &mut home.others {
        child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    }
    tokio::join!(demand(&socket, &context), demand(&socket, &context));
    for child in &mut home.others {
        assert!(child.wait().unwrap().success());
    }
    let record = record::load(&home.records(), &socket).unwrap();
    let [spawn]: [_; 1] = record.spawns.try_into().unwrap();
    assert_eq!(home.herdr_pids(), [spawn.pid.unwrap()]);
}
