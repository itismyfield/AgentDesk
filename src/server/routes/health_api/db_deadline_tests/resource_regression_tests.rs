use std::io::{Read, Seek};
use std::net::SocketAddr;
use std::process::Command;
use std::time::Duration;

use super::{Db, http_get, reasons};

const ALONE: &str = "HEALTH_DB_DEADLINE_RESOURCE_RERUN";
const RERUN_LIMIT: Duration = Duration::from_secs(120);
const SEGMENTS: usize = 3;
const REQUESTS: usize = 16;
const MAX_CONNECTIONS: usize = 8;
pub(super) const THREAD_SLACK: usize = 4;

pub(in crate::server::routes::health_api) fn rerun_alone(test: &str) -> bool {
    if std::env::var_os(ALONE).is_some() {
        return false;
    }
    let name = test.split_once("::").expect("a full test path").1;
    let mut log = tempfile::tempfile().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1", "--nocapture"])
        .env(ALONE, "1")
        .stdout(log.try_clone().unwrap())
        .stderr(log.try_clone().unwrap())
        .spawn()
        .expect("rerun the test binary");
    let status = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(crate::test_support::wait::poll_within(
            async || {
                child
                    .try_wait()
                    .unwrap()
                    .ok_or_else(|| "rerun process has not exited".into())
            },
            RERUN_LIMIT,
            "isolated test rerun",
        )) {
        Ok(status) => Some(status),
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    };
    let mut output = String::new();
    log.rewind().unwrap();
    log.read_to_string(&mut output).unwrap();
    assert!(
        status.is_some_and(|status| status.success())
            && output.contains("test result: ok. 1 passed"),
        "the rerun of {name} failed ({status:?}):\n{output}"
    );
    true
}

#[cfg(target_os = "linux")]
pub(super) fn process_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("read /proc/self/task")
        .count()
}

#[cfg(target_os = "macos")]
pub(super) fn process_threads() -> usize {
    // SAFETY: `info` is a plain C struct the call fills, and `size` is its exact size.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            std::process::id() as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            (&mut info as *mut libc::proc_taskinfo).cast(),
            size,
        )
    };
    assert_eq!(read, size, "proc_pidinfo(PROC_PIDTASKINFO) failed");
    usize::try_from(info.pti_threadnum).expect("a thread count")
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn process_threads() -> usize {
    panic!("no process thread count on this platform")
}

#[derive(Debug)]
struct Sample {
    threads: usize,
    pool: usize,
    accepted: usize,
    open: usize,
}

async fn sample(db: &Db) -> Sample {
    db.settle().await;
    Sample {
        threads: process_threads(),
        pool: db.pool.size() as usize,
        accepted: db.proxy.accepted(),
        open: db.proxy.open(),
    }
}

async fn requests(addr: SocketAddr) {
    for n in 0..REQUESTS {
        let path = if n % 2 == 0 {
            "/health"
        } else {
            "/health/detail"
        };
        let (status, body, _) = http_get(addr, path).await;
        assert_eq!(body["db"], true, "{path}: {status} {body}");
        assert!(!reasons(&body).iter().any(|r| r == "db_slow"), "{body}");
    }
}

pub(super) async fn repeated_requests_keep_resources(db: &Db, addr: SocketAddr) {
    requests(addr).await;
    let base = sample(db).await;
    for segment in 1..=SEGMENTS {
        requests(addr).await;
        let now = sample(db).await;
        let context = format!("segment {segment}: {base:?} -> {now:?}");
        assert!(now.pool <= MAX_CONNECTIONS, "{context}");
        assert!(now.open <= MAX_CONNECTIONS, "{context}");
        assert!(
            now.accepted - base.accepted <= MAX_CONNECTIONS - base.pool,
            "{context}"
        );
        assert!(now.threads <= base.threads + THREAD_SLACK, "{context}");
    }
}

pub(super) async fn connections_return_after_cuts(db: &Db) {
    let now = sample(db).await;
    assert!(
        now.pool <= MAX_CONNECTIONS && now.open <= MAX_CONNECTIONS,
        "{now:?}"
    );
}
