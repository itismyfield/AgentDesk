pub(crate) mod child_group;
pub use child_group::ProcessGroupProbe;
#[cfg(unix)]
pub use child_group::process_group_probe;
#[cfg(unix)]
pub(crate) use child_group::unix_process_presence;
pub mod reaping;
pub mod stream_child;

mod output;
pub use output::{
    CapturedStream, GroupOutput, GroupStop, capture_group_output, output_within,
    wait_with_output_timeout,
};

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::services::provider::{CancelToken, cancel_requested};

pub async fn quiet_status(mut command: Command, args: &[&str], timeout: Duration) -> Option<i32> {
    use std::process::Stdio;
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    tokio::time::timeout(timeout, command.status())
        .await
        .ok()?
        .ok()?
        .code()
}

pub struct SimpleCancelWatcher {
    armed: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl SimpleCancelWatcher {
    pub fn disarm(self) {}
}

impl Drop for SimpleCancelWatcher {
    fn drop(&mut self) {
        self.armed.store(false, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn spawn_simple_cancel_watcher(
    cancel_token: Option<Arc<CancelToken>>,
    child_pid: u32,
) -> SimpleCancelWatcher {
    let Some(token) = cancel_token else {
        return SimpleCancelWatcher {
            armed: Arc::new(AtomicBool::new(false)),
            handle: None,
        };
    };

    let armed = Arc::new(AtomicBool::new(true));
    let armed_thread = armed.clone();
    let child_identity = ProcessIdentity::capture(child_pid);

    let handle = std::thread::Builder::new()
        .name("simple-cancel-watcher".to_string())
        .spawn(move || {
            let poll = Duration::from_millis(100);
            while armed_thread.load(Ordering::Relaxed) {
                if cancel_requested(Some(token.as_ref())) {
                    if armed_thread.load(Ordering::Relaxed) {
                        kill_pid_tree_if_identity_matches(child_pid, child_identity);
                    }
                    return;
                }
                std::thread::sleep(poll);
            }
        })
        .ok();

    SimpleCancelWatcher { armed, handle }
}

pub(crate) fn run_simple_cancellable_command(
    mut command: Command,
    token: Option<Arc<CancelToken>>,
    prompt: Option<&str>,
    provider: &str,
    read_error: &str,
) -> Result<std::process::Output, String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("Failed to start {provider}: {e}"))?;
    let pid = child.id();
    crate::services::provider::register_child_pid(token.as_deref(), pid);
    let generation = token.as_ref().map(|token| token.child_reap_generation());
    let note_end = || {
        if let (Some(token), Some(generation)) = (&token, generation) {
            token.note_child_exit(generation);
        }
    };
    let cancelled = || format!("{provider} request cancelled");
    if cancel_requested(token.as_deref()) {
        kill_child_tree(&mut child);
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            note_end();
        }
        return Err(cancelled());
    }
    let watcher = spawn_simple_cancel_watcher(token.clone(), pid);
    if let Some(prompt) = prompt
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = std::io::Write::write_all(&mut stdin, prompt.as_bytes());
    }
    let result = child.wait_with_output();
    watcher.disarm();
    let was_cancelled = cancel_requested(token.as_deref());
    let output = result.map_err(|e| format!("{read_error}: {e}"))?;
    note_end();
    if was_cancelled {
        return Err(cancelled());
    }
    Ok(output)
}

pub fn configure_child_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
}

pub fn process_is_alive(pid: u32) -> bool {
    if pid == 0 || i32::try_from(pid).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        unix_process_presence(pid) == ProcessGroupProbe::Live
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
        };
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let mut exit_code = 0u32;
        // SAFETY: the handle is checked before use and closed exactly once.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let read = GetExitCodeProcess(handle, &mut exit_code) != 0;
            CloseHandle(handle);
            !read || exit_code == STILL_ACTIVE as u32
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessIdentity {
    starttime: Option<u128>,
    macos_lstart_hash: Option<u128>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessIdentityProbe {
    Same,
    GoneOrReused,
    ProbeError,
}

impl ProcessIdentity {
    pub fn capture(pid: u32) -> Self {
        Self {
            starttime: read_process_starttime(pid),
            macos_lstart_hash: read_lstart_hash_macos(pid),
        }
    }

    fn compare(&self, pid: u32) -> Option<bool> {
        let same = |saved: Option<u128>, read: fn(u32) -> Option<u128>| {
            saved.and_then(|saved| read(pid).map(|current| current == saved))
        };
        same(self.starttime, read_process_starttime)
            .or_else(|| same(self.macos_lstart_hash, read_lstart_hash_macos))
    }

    pub fn matches(&self, pid: u32) -> bool {
        !self.has_baseline() || self.compare(pid) == Some(true)
    }

    pub fn probe(&self, pid: u32) -> ProcessIdentityProbe {
        #[cfg(unix)]
        match unix_process_presence(pid) {
            ProcessGroupProbe::Gone => return ProcessIdentityProbe::GoneOrReused,
            ProcessGroupProbe::ProbeError => return ProcessIdentityProbe::ProbeError,
            ProcessGroupProbe::Live => {}
        }
        match self.compare(pid) {
            Some(true) => ProcessIdentityProbe::Same,
            Some(false) => ProcessIdentityProbe::GoneOrReused,
            None => ProcessIdentityProbe::ProbeError,
        }
    }

    #[cfg(any(test, unix))]
    pub(crate) fn from_persisted(starttime: Option<u128>, lstart_hash: Option<u128>) -> Self {
        Self {
            starttime,
            macos_lstart_hash: lstart_hash.filter(|_| cfg!(target_os = "macos")),
        }
    }

    pub(crate) fn persisted_starttime(&self) -> Option<u128> {
        self.starttime
    }

    pub(crate) fn persisted_macos_lstart_hash(&self) -> Option<u128> {
        self.macos_lstart_hash
    }

    fn has_baseline(&self) -> bool {
        self.starttime.is_some() || self.macos_lstart_hash.is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn raw_starttime(&self) -> Option<u128> {
        self.starttime.or(self.macos_lstart_hash)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_raw_for_test(starttime: Option<u128>) -> Self {
        Self {
            starttime,
            macos_lstart_hash: None,
        }
    }
}

#[cfg(unix)]
pub fn recorded_group_gone(
    pid: u32,
    pgid: u32,
    starttime: Option<u128>,
    macos_lstart_hash: Option<u128>,
) -> bool {
    if pid == 0 || pid > i32::MAX as u32 || pgid == 0 || pgid > i32::MAX as u32 {
        return false;
    }
    ProcessIdentity::from_persisted(starttime, macos_lstart_hash).probe(pid)
        == ProcessIdentityProbe::GoneOrReused
        && process_group_probe(pgid) == ProcessGroupProbe::Gone
}

fn read_process_starttime(pid: u32) -> Option<u128> {
    #[cfg(target_os = "linux")]
    {
        return get_process_starttime(pid as i32).map(|v| v as u128);
    }
    #[cfg(target_os = "macos")]
    {
        return bsdinfo_macos(pid).map(|info| {
            u128::from(info.pbi_start_tvsec) * 1_000_000 + u128::from(info.pbi_start_tvusec)
        });
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn bsdinfo_macos(pid: u32) -> Option<libc::proc_bsdinfo> {
    use std::mem::MaybeUninit;
    let mut info: MaybeUninit<libc::proc_bsdinfo> = MaybeUninit::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes up to `size` bytes into `info` when it
    // returns a positive value. We check the return code before reading.
    let ret = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr() as *mut libc::c_void,
            size,
        )
    };
    if ret <= 0 || ret < size {
        return None;
    }
    // SAFETY: proc_pidinfo wrote a full struct.
    Some(unsafe { info.assume_init() })
}

#[cfg(not(target_os = "macos"))]
fn read_lstart_hash_macos(_pid: u32) -> Option<u128> {
    None
}

#[cfg(target_os = "macos")]
fn read_lstart_hash_macos(pid: u32) -> Option<u128> {
    use std::hash::{Hash, Hasher};

    let output = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let lstart = String::from_utf8_lossy(&output.stdout);
    let lstart = lstart.trim();
    if lstart.is_empty() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    lstart.hash(&mut hasher);
    Some(hasher.finish() as u128)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn pid_has_process_group(pid: u32) -> bool {
    unsafe { libc::getpgid(pid as libc::pid_t) >= 0 }
}

#[cfg(all(unix, target_os = "linux"))]
fn pid_is_zombie(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            parse_linux_proc_stat_after_comm(&stat)
                .and_then(|rest| rest.split_whitespace().next())
                .map(str::to_string)
        })
        .is_some_and(|state| state == "Z")
}

#[cfg(all(unix, target_os = "macos"))]
fn pid_is_zombie(pid: u32) -> bool {
    bsdinfo_macos(pid).is_some_and(|info| info.pbi_status == libc::SZOMB)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn pid_is_zombie(_pid: u32) -> bool {
    false
}

#[cfg(all(unix, target_os = "linux"))]
fn parse_linux_proc_stat_after_comm(stat: &str) -> Option<&str> {
    stat.rsplit_once(") ").map(|(_, rest)| rest)
}

#[cfg(all(unix, target_os = "linux"))]
fn parse_linux_proc_stat_starttime(stat: &str) -> Option<u64> {
    let after_comm = parse_linux_proc_stat_after_comm(stat)?;
    after_comm
        .split_whitespace()
        .nth(19)
        .and_then(|field| field.parse().ok())
}

#[cfg(unix)]
fn should_escalate_process_group_after_grace(
    leader_exists: bool,
    leader_identity_matches: bool,
    group_exists_after_leader_exit: bool,
) -> bool {
    if leader_exists {
        leader_identity_matches
    } else {
        group_exists_after_leader_exit
    }
}

pub fn kill_pid_tree(pid: u32) {
    kill_pid_tree_with_identity(pid, ProcessIdentity::capture(pid));
}

#[cfg(unix)]
pub fn kill_pid_tree_if_identity_matches(pid: u32, identity: ProcessIdentity) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if !identity.has_baseline() {
        tracing::debug!(
            pid,
            "skip kill_pid_tree for simple cancel watcher because child PID identity was not captured"
        );
        return false;
    }
    if !identity.matches(pid) {
        tracing::debug!(
            pid,
            "skip kill_pid_tree for simple cancel watcher because child PID identity no longer matches"
        );
        return false;
    }
    kill_pid_tree_with_identity(pid, identity)
}

#[cfg(not(unix))]
pub(crate) fn kill_pid_tree_if_identity_matches(pid: u32, identity: ProcessIdentity) -> bool {
    kill_pid_tree_with_identity(pid, identity)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn kill_pid_tree_with_identity(pid: u32, identity: ProcessIdentity) -> bool {
    unsafe {
        let ret = libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        let mut signalled = ret == 0;
        if ret != 0 {
            signalled = libc::kill(pid as libc::pid_t, libc::SIGTERM) == 0;
            std::thread::sleep(std::time::Duration::from_millis(200));
            if identity.matches(pid) {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        } else {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let leader_exists =
                process_is_alive(pid) && pid_has_process_group(pid) && !pid_is_zombie(pid);
            if should_escalate_process_group_after_grace(
                leader_exists,
                leader_exists && identity.matches(pid),
                !leader_exists && process_group_probe(pid) == ProcessGroupProbe::Live,
            ) {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
        signalled
    }
}

#[cfg(not(unix))]
fn kill_pid_tree_with_identity(pid: u32, _identity: ProcessIdentity) -> bool {
    std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output()
        .is_ok_and(|output| output.status.success())
}

pub fn kill_child_tree(child: &mut std::process::Child) {
    kill_pid_tree(child.id());
    std::thread::sleep(std::time::Duration::from_millis(200));
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
}

pub fn shell_escape(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(target_os = "linux")]
fn get_process_starttime(pid: i32) -> Option<u64> {
    let stat_path = format!("/proc/{}/stat", pid);
    let content = std::fs::read_to_string(stat_path).ok()?;
    parse_linux_proc_stat_starttime(&content)
}

#[cfg(all(test, unix))]
mod process_group_tests {
    use super::*;
    use std::io::Read;
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn configured_process_group_kill_reaps_grandchild() {
        let temp = tempfile::tempdir().expect("tempdir");
        let grandchild_pid_path = temp.path().join("grandchild.pid");
        let script = format!(
            "sleep 100 & echo $! > {}; wait",
            shell_escape(&grandchild_pid_path.display().to_string())
        );

        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        configure_child_process_group(&mut command);
        let mut child = command.spawn().expect("wrapper shell should spawn");
        let child_pid = child.id();
        let child_identity = ProcessIdentity::capture(child_pid);

        assert_eq!(child_identity.probe(child_pid), ProcessIdentityProbe::Same);
        assert!(process_is_alive(child_pid));
        assert_eq!(process_group_probe(child_pid), ProcessGroupProbe::Live);

        let grandchild_pid =
            wait_for_pid_file(&grandchild_pid_path).expect("wrapper should write grandchild pid");
        assert!(
            process_is_running(grandchild_pid),
            "grandchild should be alive before process-group kill"
        );

        kill_pid_tree(child_pid);
        let _ = child.wait();
        assert!(!process_is_alive(child_pid));

        assert!(
            wait_until_not_running(grandchild_pid, Duration::from_secs(3)),
            "grandchild should be reaped by process-group kill"
        );
        assert_eq!(
            child_identity.probe(child_pid),
            ProcessIdentityProbe::GoneOrReused
        );
        assert_eq!(process_group_probe(child_pid), ProcessGroupProbe::Gone);
    }

    fn wait_for_pid_file(path: &std::path::Path) -> Option<u32> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(mut file) = std::fs::File::open(path) {
                let mut contents = String::new();
                if file.read_to_string(&mut contents).is_ok()
                    && let Ok(pid) = contents.trim().parse::<u32>()
                {
                    return Some(pid);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_until_not_running(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !process_is_running(pid) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[allow(unsafe_code)]
    fn process_is_running(pid: u32) -> bool {
        (unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }) && !super::pid_is_zombie(pid)
    }
}

#[cfg(all(test, unix))]
mod simple_cancel_watcher_tests {
    use super::{
        configure_child_process_group, should_escalate_process_group_after_grace,
        spawn_simple_cancel_watcher,
    };
    use crate::services::provider::CancelToken;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    #[test]
    fn group_escalation_requires_identity_match_while_leader_pid_exists() {
        assert!(
            !should_escalate_process_group_after_grace(true, false, true,),
            "an existing leader PID with mismatched identity must not use the leader-exit path"
        );
        assert!(should_escalate_process_group_after_grace(true, true, false,));
        assert!(should_escalate_process_group_after_grace(
            false, false, true,
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_proc_stat_parser_handles_comm_with_spaces_and_parens() {
        let stat =
            "123 (worker ) with spaces) Z 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 424242 20";

        assert_eq!(
            super::parse_linux_proc_stat_after_comm(stat),
            Some("Z 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 424242 20")
        );
        assert_eq!(super::parse_linux_proc_stat_starttime(stat), Some(424242));
    }

    #[test]
    fn watcher_kills_sleeping_child_when_token_is_cancelled() {
        let mut command = Command::new("sleep");
        command.arg("30");
        configure_child_process_group(&mut command);
        let mut child = command.spawn().expect("sleep should spawn");
        let pid = child.id();

        let token = Arc::new(CancelToken::new());
        let watcher = spawn_simple_cancel_watcher(Some(token.clone()), pid);

        let cancel_at = Instant::now();
        token.cancelled.store(true, Ordering::Relaxed);

        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break status;
            }
            if cancel_at.elapsed() > Duration::from_secs(2) {
                let _ = child.kill();
                panic!(
                    "watcher did not kill child within 2s of cancel; elapsed {:?}",
                    cancel_at.elapsed()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };

        assert!(
            !status.success(),
            "expected non-zero exit because watcher killed the child, got {:?}",
            status
        );
        watcher.disarm();
    }

    #[test]
    fn watcher_is_noop_without_token() {
        let watcher = spawn_simple_cancel_watcher(None, 0);
        watcher.disarm();
    }

    #[test]
    fn watcher_armed_before_stdin_write_honours_immediate_cancel() {
        use std::process::Stdio;

        let mut command = Command::new("sh");
        command.args(["-c", "cat > /dev/null"]);
        configure_child_process_group(&mut command);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("cat should spawn");
        let pid = child.id();

        let token = Arc::new(CancelToken::new());
        let watcher = spawn_simple_cancel_watcher(Some(token.clone()), pid);

        let _stdin = child.stdin.take();
        let cancel_at = Instant::now();
        token.cancelled.store(true, Ordering::Relaxed);

        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break status;
            }
            if cancel_at.elapsed() > Duration::from_secs(2) {
                let _ = child.kill();
                panic!(
                    "watcher armed pre-stdin did not kill child within 2s; elapsed {:?}",
                    cancel_at.elapsed()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            !status.success(),
            "expected non-zero exit because watcher killed the child, got {:?}",
            status
        );
        watcher.disarm();
    }

    #[test]
    fn kill_pid_tree_kills_group_when_leader_exits_but_descendant_ignores_sigterm() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let descendant_pid_path = temp.path().join("descendant.pid");

        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(
                r#"
                trap 'exit 0' TERM
                sh -c 'trap "" TERM; printf "%s\n" "$$" > "$DESCENDANT_PID_FILE"; exec sleep 60' &
                wait
                "#,
            )
            .env("DESCENDANT_PID_FILE", &descendant_pid_path);
        configure_child_process_group(&mut command);
        let mut child = command.spawn().expect("leader shell should spawn");
        let leader_pid = child.id();

        let descendant_pid = {
            let started_at = Instant::now();
            loop {
                if let Ok(raw) = std::fs::read_to_string(&descendant_pid_path) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        break trimmed.parse::<u32>().expect("descendant pid");
                    }
                }
                if started_at.elapsed() > Duration::from_secs(2) {
                    let _ = child.kill();
                    panic!("descendant did not write pid file within 2s");
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        };

        assert!(
            process_is_running(descendant_pid),
            "descendant should be alive before kill"
        );
        super::kill_pid_tree(leader_pid);

        let deadline = Instant::now() + Duration::from_secs(2);
        while process_is_running(descendant_pid) {
            if Instant::now() >= deadline {
                force_kill_process_for_test(descendant_pid);
                let _ = child.kill();
                panic!("descendant pid {descendant_pid} survived leader-exit group SIGKILL path");
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let _ = child.wait();
    }

    #[test]
    fn watcher_reaps_grandchild_when_child_uses_process_group() {
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 30 & wait"]);
        configure_child_process_group(&mut command);
        let mut child = command.spawn().expect("sh wrapper should spawn");
        let pid = child.id();

        let token = Arc::new(CancelToken::new());
        let watcher = spawn_simple_cancel_watcher(Some(token.clone()), pid);
        std::thread::sleep(Duration::from_millis(200));
        token.cancelled.store(true, Ordering::Relaxed);

        let cancel_at = Instant::now();
        let status = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break status;
            }
            if cancel_at.elapsed() > Duration::from_secs(3) {
                let _ = child.kill();
                panic!(
                    "watcher did not kill process group within 3s; elapsed {:?}",
                    cancel_at.elapsed()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            !status.success(),
            "expected non-zero exit after group kill, got {:?}",
            status
        );
        watcher.disarm();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn process_identity_captures_real_starttime_on_supported_platforms() {
        use super::ProcessIdentity;

        let mut child = Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("sleep should spawn");
        let pid = child.id();

        let identity = ProcessIdentity::capture(pid);
        assert!(
            identity.raw_starttime().is_some(),
            "Linux/macOS reader must produce a non-empty starttime; \
             empty snapshot would silently disable the #2320 guard"
        );
        assert!(
            identity.matches(pid),
            "captured identity must match the live PID"
        );

        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn process_identity_fails_closed_when_pid_no_longer_exists() {
        use super::ProcessIdentity;

        let mut child = Command::new("sh")
            .args(["-c", "true"])
            .spawn()
            .expect("true should spawn");
        let pid = child.id();
        let identity = ProcessIdentity::capture(pid);
        let _ = child.wait();
        for _ in 0..20 {
            if super::read_process_starttime(pid).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !identity.matches(pid),
            "after the original PID's process has gone, matches() must \
             return false so SIGKILL is skipped"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn process_identity_mismatch_returns_false_for_live_pid() {
        use super::ProcessIdentity;

        let mut child = Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("sleep should spawn");
        let pid = child.id();

        let live = ProcessIdentity::capture(pid);
        let bogus =
            ProcessIdentity::from_raw_for_test(live.raw_starttime().map(|s| s.wrapping_add(1)));
        assert!(
            !bogus.matches(pid),
            "different starttime for same PID must be treated as PID reuse"
        );

        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn simple_cancel_identity_guard_skips_initial_sigterm_for_mismatched_pid() {
        use super::ProcessIdentity;

        let mut child = Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("sleep should spawn");
        let pid = child.id();

        let live = ProcessIdentity::capture(pid);
        let bogus =
            ProcessIdentity::from_raw_for_test(live.raw_starttime().map(|s| s.wrapping_add(1)));

        assert!(
            !super::kill_pid_tree_if_identity_matches(pid, bogus),
            "mismatched identity must skip kill_pid_tree before SIGTERM"
        );
        assert!(
            process_is_running(pid),
            "mismatched identity path must not signal the live process"
        );

        let _ = child.kill();
        let _ = child.wait();
    }

    #[allow(unsafe_code)]
    fn process_is_running(pid: u32) -> bool {
        (unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }) && !super::pid_is_zombie(pid)
    }

    #[allow(unsafe_code)]
    fn force_kill_process_for_test(pid: u32) {
        let _ = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}
