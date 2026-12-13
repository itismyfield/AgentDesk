use super::*;

#[cfg(unix)]
pub(super) async fn wait_for_pid_exit(pid: u32, deadline: Duration) -> bool {
    if pid == 0 {
        tokio::time::sleep(deadline).await;
        return false;
    }

    #[allow(unsafe_code)]
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if !alive {
        return true;
    }

    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    let join = tokio::task::spawn_blocking(move || {
        let exited = wait_for_pid_exit_blocking(pid, deadline);
        let _ = tx.send(exited);
    });

    match tokio::time::timeout(deadline, rx).await {
        Ok(Ok(exited)) => {
            let _ = join.await;
            exited
        }
        _ => false,
    }
}

#[cfg(not(unix))]
pub(super) async fn wait_for_pid_exit(_pid: u32, deadline: Duration) -> bool {
    tokio::time::sleep(deadline).await;
    false
}

#[cfg(target_os = "macos")]
fn wait_for_pid_exit_blocking(pid: u32, deadline: Duration) -> bool {
    #[allow(unsafe_code)]
    unsafe {
        let kq = libc::kqueue();
        if kq < 0 {
            return wait_for_pid_exit_kill_fallback(pid, deadline);
        }
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let zero = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let reg = libc::kevent(
            kq,
            &change as *const _,
            1,
            std::ptr::null_mut(),
            0,
            &zero as *const _,
        );
        if reg < 0 {
            libc::close(kq);
            return wait_for_pid_exit_kill_fallback(pid, deadline);
        }

        let mut event: libc::kevent = std::mem::zeroed();
        let ts = libc::timespec {
            tv_sec: deadline.as_secs() as libc::time_t,
            tv_nsec: deadline.subsec_nanos() as libc::c_long,
        };
        let n = libc::kevent(
            kq,
            std::ptr::null(),
            0,
            &mut event as *mut _,
            1,
            &ts as *const _,
        );
        libc::close(kq);
        if n < 0 {
            return wait_for_pid_exit_kill_fallback(pid, deadline);
        }
        if n == 0 {
            return false;
        }
        true
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn wait_for_pid_exit_blocking(pid: u32, deadline: Duration) -> bool {
    #[allow(unsafe_code)]
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0_u32) as libc::c_int;
        if fd < 0 {
            return wait_for_pid_exit_kill_fallback(pid, deadline);
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms: libc::c_int = deadline.as_millis().try_into().unwrap_or(libc::c_int::MAX);
        let n = libc::poll(&mut pfd as *mut _, 1, timeout_ms);
        libc::close(fd);
        if n < 0 {
            return wait_for_pid_exit_kill_fallback(pid, deadline);
        }
        n > 0
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn wait_for_pid_exit_blocking(pid: u32, deadline: Duration) -> bool {
    wait_for_pid_exit_kill_fallback(pid, deadline)
}

#[cfg(unix)]
fn wait_for_pid_exit_kill_fallback(_pid: u32, deadline: Duration) -> bool {
    std::thread::sleep(deadline);
    false
}

#[cfg(all(test, unix))]
mod pid_exit_tests {
    use super::wait_for_pid_exit;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[tokio::test(flavor = "current_thread")]
    async fn wait_for_pid_exit_returns_immediately_for_nonexistent_pid() {
        let started = Instant::now();
        let exited = wait_for_pid_exit(4_000_000, Duration::from_secs(5)).await;
        let elapsed = started.elapsed();
        assert!(
            exited,
            "nonexistent PID must be reported as already-exited (kill(pid,0) -> ESRCH)"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "nonexistent PID short-circuit must not honour the full deadline (took {elapsed:?})"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wait_for_pid_exit_observes_child_termination() {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();

        let killer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            #[allow(unsafe_code)]
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        });

        let started = Instant::now();
        let exited = wait_for_pid_exit(pid, Duration::from_secs(2)).await;
        let elapsed = started.elapsed();

        let _ = child.wait();
        let _ = killer.await;

        assert!(
            exited,
            "wait_for_pid_exit must report exit for killed child"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "OS-level exit notification must beat the upper bound by a comfortable margin (took {elapsed:?})"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wait_for_pid_exit_times_out_when_child_keeps_running() {
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();

        let started = Instant::now();
        let exited = wait_for_pid_exit(pid, Duration::from_millis(200)).await;
        let elapsed = started.elapsed();

        #[allow(unsafe_code)]
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = child.wait();

        assert!(
            !exited,
            "long-running child must not be reported as exited within the upper bound"
        );
        assert!(
            elapsed >= Duration::from_millis(180),
            "the upper bound must actually be honoured (took only {elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "the upper bound must not be exceeded by more than scheduler jitter (took {elapsed:?})"
        );
    }
}
