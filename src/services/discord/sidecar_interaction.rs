//! Native `/sidecar` slash-command interaction handling.
//!
//! Deterministic (no AI turn): `/sidecar` posts an ephemeral card with two
//! string-select dropdowns (host Mac + target device) plus 연결/해제 buttons.
//! Selecting the host Mac re-queries that Mac's connectable devices and
//! re-renders the device dropdown, so the list reflects whichever Mac is
//! chosen and refreshes on each (re)selection. Selections are stored in an
//! in-memory pending map keyed by the card's message id; on button click the
//! chosen `SidecarLauncher` action runs locally on the Mac that hosts this
//! dcserver and over SSH on the other one.

use std::future::Future;
use std::io;
use std::process::{Output, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use super::{Data, Error, check_auth};

/// Host Macs offered by the picker; each name is also its SSH alias.
const SIDECAR_MACS: [&str; 2] = ["mac-book", "mac-mini"];
/// Local Mac when this host's name matches no picker entry (previous fixed value).
const SIDECAR_FALLBACK_LOCAL_MAC: &str = "mac-book";

/// How long a posted picker stays interactive before it is considered stale.
const SIDECAR_PENDING_TTL: Duration = Duration::from_secs(30 * 60);
/// How long to wait for connect/disconnect output (including SSH).
const SIDECAR_ACTION_TIMEOUT: Duration = Duration::from_secs(20);
/// Cap on the device-listing probe. Generous enough for the SSH probe; the
/// local probe returns near-instantly so it never approaches this.
const SIDECAR_DEVICES_TIMEOUT: Duration = Duration::from_secs(8);

struct SidecarPending {
    mac: Option<String>,
    device: Option<String>,
    owner: serenity::UserId,
    updated_at: Instant,
}

static SIDECAR_PENDING: LazyLock<dashmap::DashMap<serenity::MessageId, SidecarPending>> =
    LazyLock::new(dashmap::DashMap::new);

/// Record a freshly-posted picker so its dropdown selections can be tracked.
/// `mac` is the host pre-selected at post time (the device list was queried for it).
pub(in crate::services::discord) fn remember_sidecar_pending(
    message_id: serenity::MessageId,
    owner: serenity::UserId,
    mac: Option<String>,
) {
    SIDECAR_PENDING.insert(
        message_id,
        SidecarPending {
            mac,
            device: None,
            owner,
            updated_at: Instant::now(),
        },
    );
}

fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/Users/itismyfield".to_string())
}

/// Picker entry for the host named `hostname`: case and punctuation are
/// ignored, so `MacBook-Pro-14` is `mac-book` and `Mac-mini` is `mac-mini`.
fn sidecar_local_mac_for(hostname: &str) -> &'static str {
    let squash = |name: &str| -> String {
        name.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let host = squash(hostname);
    SIDECAR_MACS
        .into_iter()
        .find(|mac| host.starts_with(&squash(mac)))
        .unwrap_or(SIDECAR_FALLBACK_LOCAL_MAC)
}

/// The picker entry for the Mac running this dcserver.
pub(in crate::services::discord) fn sidecar_local_mac() -> &'static str {
    static LOCAL: LazyLock<&'static str> = LazyLock::new(|| {
        sidecar_local_mac_for(&crate::services::platform::shell::health_hostname_short())
    });
    *LOCAL
}

/// `SidecarLauncher` on `mac`: the local binary for this host, otherwise over
/// SSH (key/agent auth). `None` for a name outside the picker.
fn sidecar_launcher(
    mac: &str,
    local_args: &[&str],
    remote_command: &str,
) -> Option<(Command, &'static str)> {
    if mac == sidecar_local_mac() {
        let bin = format!("{}/bin/SidecarLauncher", home_dir());
        let mut c = sidecar_command(bin);
        c.args(local_args);
        return Some((c, "local"));
    }
    let host = SIDECAR_MACS.into_iter().find(|known| *known == mac)?;
    let mut c = sidecar_command("/usr/bin/ssh");
    c.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=3",
        "-o",
        "ServerAliveCountMax=3",
        host,
        remote_command,
    ]);
    Some((c, "ssh"))
}

async fn observe_sidecar_output<F>(
    action: &str,
    target_node: &str,
    transport: &str,
    execute: impl FnOnce() -> F,
) -> io::Result<Output>
where
    F: Future<Output = io::Result<Output>>,
{
    let run_id = uuid::Uuid::new_v4();
    tracing::info!(%run_id, action, target_node, transport, "Sidecar execution starting");

    let started = tokio::time::Instant::now();
    let result = execute().await;
    let elapsed_ms = started.elapsed().as_millis();
    match &result {
        Ok(output) => {
            let execution_result = if output.status.success() {
                "success"
            } else {
                "nonzero_exit"
            };
            tracing::info!(
                %run_id, action, target_node, transport, elapsed_ms, execution_result,
                exit_code = ?output.status.code(),
                "Sidecar execution completed"
            );
        }
        Err(error) if error.kind() == io::ErrorKind::TimedOut => tracing::warn!(
            %run_id, action, target_node, transport, elapsed_ms, execution_result = "unconfirmed",
            "Sidecar wait timed out"
        ),
        Err(_) => tracing::info!(
            %run_id, action, target_node, transport, elapsed_ms, execution_result = "io_error",
            "Sidecar execution error"
        ),
    }
    result
}

fn sidecar_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command.kill_on_drop(true);
    command
}

async fn read_sidecar_pipe(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

async fn sidecar_output(mut command: Command, timeout: Duration) -> io::Result<Output> {
    let mut child = command.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let output = tokio::time::timeout(timeout, async {
        let (stdout, stderr) =
            tokio::try_join!(read_sidecar_pipe(stdout), read_sidecar_pipe(stderr))?;
        let status = child.wait().await?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    })
    .await;
    match output {
        Ok(output) => output,
        Err(_) => {
            // Tokio's kill waits for the local child to be reaped.
            child.kill().await?;
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Sidecar command timed out",
            ))
        }
    }
}

/// List Sidecar-connectable devices as seen by the given host Mac.
/// Returns empty on timeout/error; the caller falls back to a static option.
pub(in crate::services::discord) async fn list_sidecar_devices_on(mac: &str) -> Vec<String> {
    let Some((mut cmd, transport)) =
        sidecar_launcher(mac, &["devices"], "~/bin/SidecarLauncher devices")
    else {
        return Vec::new();
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let output = match observe_sidecar_output("list", mac, transport, || {
        sidecar_output(cmd, SIDECAR_DEVICES_TIMEOUT)
    })
    .await
    {
        Ok(out) => out,
        Err(_) => return Vec::new(),
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .take(25)
        .collect()
}

fn select_option(
    label: &str,
    value: &str,
    selected: Option<&str>,
) -> serenity::CreateSelectMenuOption {
    let option = serenity::CreateSelectMenuOption::new(label, value);
    if selected == Some(value) {
        option.default_selection(true)
    } else {
        option
    }
}

/// Build the picker components: host-Mac dropdown, device dropdown, 연결/해제
/// buttons. `selected_mac`/`selected_device` mark the matching option as the
/// default so a re-rendered card keeps the user's visible choice.
pub(in crate::services::discord) fn build_sidecar_components(
    devices: &[String],
    selected_mac: Option<&str>,
    selected_device: Option<&str>,
) -> Vec<serenity::CreateActionRow> {
    let mac_menu = serenity::CreateSelectMenu::new(
        "sidecar:mac",
        serenity::CreateSelectMenuKind::String {
            options: SIDECAR_MACS
                .into_iter()
                .map(|mac| {
                    let label = if mac == sidecar_local_mac() {
                        format!("{mac} (이 머신)")
                    } else {
                        mac.to_string()
                    };
                    select_option(&label, mac, selected_mac)
                })
                .collect(),
        },
    )
    .placeholder("호스트 Mac 선택")
    .min_values(1)
    .max_values(1);

    let device_options: Vec<serenity::CreateSelectMenuOption> = if devices.is_empty() {
        vec![select_option("Oh의 iPad", "Oh의 iPad", selected_device)]
    } else {
        devices
            .iter()
            .map(|d| select_option(d.as_str(), d.as_str(), selected_device))
            .collect()
    };
    let device_menu = serenity::CreateSelectMenu::new(
        "sidecar:device",
        serenity::CreateSelectMenuKind::String {
            options: device_options,
        },
    )
    .placeholder("연결할 기기 선택")
    .min_values(1)
    .max_values(1);

    let connect = serenity::CreateButton::new("sidecar:connect")
        .label("연결")
        .style(serenity::ButtonStyle::Success);
    let disconnect = serenity::CreateButton::new("sidecar:disconnect")
        .label("해제")
        .style(serenity::ButtonStyle::Secondary);

    vec![
        serenity::CreateActionRow::SelectMenu(mac_menu),
        serenity::CreateActionRow::SelectMenu(device_menu),
        serenity::CreateActionRow::Buttons(vec![connect, disconnect]),
    ]
}

pub(super) fn is_sidecar_custom_id(custom_id: &str) -> bool {
    custom_id.starts_with("sidecar:")
}

fn selected_string_value(component: &serenity::ComponentInteraction) -> Option<String> {
    match &component.data.kind {
        serenity::ComponentInteractionDataKind::StringSelect { values } => values.first().cloned(),
        _ => None,
    }
}

async fn ephemeral_reply(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    message: impl Into<String>,
) -> Result<(), Error> {
    component
        .create_response(
            ctx,
            serenity::CreateInteractionResponse::Message(
                serenity::CreateInteractionResponseMessage::new()
                    .content(message)
                    .ephemeral(true),
            ),
        )
        .await?;
    Ok(())
}

fn sidecar_remote_command(action: &str, device: &str) -> String {
    use crate::services::process::shell_escape;
    format!(
        "~/bin/SidecarLauncher {} {}",
        shell_escape(action),
        shell_escape(device)
    )
}

#[derive(Debug, PartialEq, Eq)]
enum SidecarActionStatus {
    Succeeded,
    Failed,
    Unconfirmed,
}

/// Run `SidecarLauncher <action> "<device>"` on the chosen Mac.
async fn run_sidecar_action(
    mac: &str,
    action: &str,
    device: &str,
) -> (SidecarActionStatus, String) {
    let remote = sidecar_remote_command(action, device);
    let Some((mut cmd, transport)) = sidecar_launcher(mac, &[action, device], &remote) else {
        return (
            SidecarActionStatus::Failed,
            format!("알 수 없는 호스트: {mac}"),
        );
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    wait_for_sidecar_action(mac, action, transport, || {
        sidecar_output(cmd, SIDECAR_ACTION_TIMEOUT)
    })
    .await
}

async fn wait_for_sidecar_action<F: Future<Output = io::Result<Output>>>(
    mac: &str,
    action: &str,
    transport: &str,
    execute: impl FnOnce() -> F,
) -> (SidecarActionStatus, String) {
    match observe_sidecar_output(action, mac, transport, execute).await {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let mut detail = String::new();
            if !stdout.trim().is_empty() {
                detail.push_str(stdout.trim());
            }
            if !stderr.trim().is_empty() {
                if !detail.is_empty() {
                    detail.push('\n');
                }
                detail.push_str(stderr.trim());
            }
            let status = if output.status.success() {
                SidecarActionStatus::Succeeded
            } else {
                SidecarActionStatus::Failed
            };
            (status, detail)
        }
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            let status = if transport == "local" {
                SidecarActionStatus::Failed
            } else {
                SidecarActionStatus::Unconfirmed
            };
            (status, "시간 초과(20s)".to_string())
        }
        Err(e) => (SidecarActionStatus::Failed, format!("실행 실패: {e}")),
    }
}

pub(super) async fn handle_sidecar_interaction(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    let user_id = component.user.id;
    let user_name = &component.user.name;
    if !check_auth(user_id, user_name, &data.shared, &data.token).await {
        return ephemeral_reply(ctx, component, "Not authorized for this bot.").await;
    }

    let message_id = component.message.id;
    let action = component
        .data
        .custom_id
        .strip_prefix("sidecar:")
        .unwrap_or("");

    let Some((owner, updated_at)) = SIDECAR_PENDING
        .get(&message_id)
        .map(|entry| (entry.owner, entry.updated_at))
    else {
        return ephemeral_reply(
            ctx,
            component,
            "이 Sidecar 패널이 만료됐습니다. `/sidecar`를 다시 실행하세요.",
        )
        .await;
    };

    if Instant::now().duration_since(updated_at) > SIDECAR_PENDING_TTL {
        SIDECAR_PENDING.remove(&message_id);
        return ephemeral_reply(
            ctx,
            component,
            "이 Sidecar 패널이 만료됐습니다. `/sidecar`를 다시 실행하세요.",
        )
        .await;
    }

    if owner != user_id {
        return ephemeral_reply(ctx, component, "패널을 연 사용자만 조작할 수 있습니다.").await;
    }

    match action {
        "mac" => {
            let Some(mac) = selected_string_value(component) else {
                component
                    .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
                    .await?;
                return Ok(());
            };
            // Switching host invalidates the previously-picked device, since the
            // device list is re-queried per Mac.
            if let Some(mut state) = SIDECAR_PENDING.get_mut(&message_id) {
                state.mac = Some(mac.clone());
                state.device = None;
                state.updated_at = Instant::now();
            }
            // Defer the update (15-min window) so the per-Mac device probe (SSH
            // for the other Mac) can run without risking the 3-second ack timeout,
            // then re-render the device dropdown with that Mac's devices.
            component
                .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
                .await?;
            let devices = list_sidecar_devices_on(&mac).await;
            let components = build_sidecar_components(&devices, Some(&mac), None);
            component
                .edit_response(
                    ctx,
                    serenity::EditInteractionResponse::new().components(components),
                )
                .await?;
            Ok(())
        }
        "device" => {
            if let Some(value) = selected_string_value(component)
                && let Some(mut state) = SIDECAR_PENDING.get_mut(&message_id)
            {
                state.device = Some(value);
                state.updated_at = Instant::now();
            }
            // Acknowledge without changing the card; the client keeps the
            // visible selection and the value is now stored server-side.
            component
                .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
                .await?;
            Ok(())
        }
        "connect" | "disconnect" => {
            let (mac, device) = SIDECAR_PENDING
                .get(&message_id)
                .map(|s| (s.mac.clone(), s.device.clone()))
                .unwrap_or((None, None));
            let (Some(mac), Some(device)) = (mac, device) else {
                return ephemeral_reply(
                    ctx,
                    component,
                    "호스트 Mac과 기기를 모두 선택한 뒤 눌러주세요.",
                )
                .await;
            };

            // Defer the message update (15-min window) so the SSH/local action
            // can run without risking the 3-second interaction timeout.
            component
                .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
                .await?;

            let (status, detail) = run_sidecar_action(&mac, action, &device).await;
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ◀ [{user_name}] /sidecar {action} mac={mac} device={device} status={status:?}"
            );

            let head = match (status, action) {
                (SidecarActionStatus::Succeeded, "connect") => {
                    format!("✅ **{mac}** 에 `{device}` Sidecar 연결됨")
                }
                (SidecarActionStatus::Succeeded, _) => {
                    format!("✅ **{mac}** 에서 `{device}` Sidecar 해제됨")
                }
                (SidecarActionStatus::Failed, "connect") => {
                    format!("⛔ **{mac}** `{device}` 연결 실패")
                }
                (SidecarActionStatus::Failed, _) => format!("⛔ **{mac}** `{device}` 해제 실패"),
                (SidecarActionStatus::Unconfirmed, _) => {
                    format!("⚠️ **{mac}** `{device}` 원격 결과 미확인")
                }
            };
            let body = if detail.is_empty() {
                head
            } else {
                format!("{head}\n```\n{detail}\n```")
            };

            component
                .edit_response(
                    ctx,
                    serenity::EditInteractionResponse::new()
                        .content(body)
                        .components(Vec::new()),
                )
                .await?;
            SIDECAR_PENDING.remove(&message_id);
            Ok(())
        }
        _ => ephemeral_reply(ctx, component, "알 수 없는 Sidecar 동작입니다.").await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn sidecar_launcher_is_reaped_on_timeout_and_cancellation() {
        use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("launcher.py");
        std::fs::write(
            &launcher,
            r#"import os, pathlib, sys, time
if len(sys.argv) == 1:
    print('iPad')
    print('done', file=sys.stderr)
else:
    pathlib.Path(sys.argv[1]).write_text(str(os.getpid()))
    time.sleep(8)
    pathlib.Path(sys.argv[2]).touch()
"#,
        )
        .unwrap();

        for timeout in [true, false] {
            let pid_file = dir.path().join(format!("pid-{timeout}"));
            let sentinel = dir.path().join(format!("sentinel-{timeout}"));
            let mut command = sidecar_command("python3");
            command
                .args([&launcher, &pid_file, &sentinel])
                .stdout(Stdio::piped());
            if timeout {
                // Exercise explicit timeout cleanup independently of cancellation cleanup.
                command.kill_on_drop(false);
            }
            let budget = if timeout {
                Duration::from_secs(2)
            } else {
                WAIT_CAP
            };
            let mut running = Box::pin(sidecar_output(command, budget));
            let pid: libc::pid_t = tokio::select! {
                started = poll_within(async || {
                    let pid = std::fs::read_to_string(&pid_file).map_err(|e| e.to_string())?;
                    pid.parse::<libc::pid_t>().map_err(|e| e.to_string())
                }, WAIT_CAP, "Sidecar launcher pid") => started.unwrap(),
                result = &mut running => panic!("launcher exited before writing its pid: {result:?}"),
            };
            let reaped = || {
                // Signal 0 observes the process without changing it.
                let result = unsafe { libc::kill(pid, 0) };
                result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            };

            if timeout {
                let error = await_within(running, WAIT_CAP).await.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
                assert!(reaped(), "launcher {pid} still present at timeout return");
            } else {
                drop(running);
                poll_within(
                    async || reaped().then_some(()).ok_or_else(|| pid.to_string()),
                    Duration::from_secs(2),
                    "canceled Sidecar launcher reaped",
                )
                .await
                .unwrap();
            }
            assert!(!sentinel.exists());
        }

        let mut command = sidecar_command("python3");
        command
            .arg(&launcher)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = await_within(sidecar_output(command, WAIT_CAP), WAIT_CAP)
            .await
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"iPad\n");
        assert_eq!(output.stderr, b"done\n");
    }

    #[test]
    fn sidecar_wait_observability_records_timeout_once() {
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
            let result = runtime.block_on(await_within(
                wait_for_sidecar_action("mac-mini", "connect", "ssh", || async {
                    Err(io::Error::from(io::ErrorKind::TimedOut))
                }),
                WAIT_CAP,
            ));
            assert_eq!(
                result,
                (
                    SidecarActionStatus::Unconfirmed,
                    "시간 초과(20s)".to_string()
                )
            );
        });
        let warnings: Vec<_> = logs
            .lines()
            .filter(|line| line.trim_start().starts_with("WARN "))
            .collect();
        assert_eq!(warnings.len(), 1, "{logs}");
        assert!(warnings[0].contains("Sidecar wait timed out"), "{logs}");
        assert!(
            warnings[0].contains("execution_result=\"unconfirmed\""),
            "{logs}"
        );
        assert!(!logs.contains("Sidecar execution completed"), "{logs}");
    }

    /// Local/SSH routing follows the real host names of both Macs; an
    /// unrecognised host keeps the previous mac-book default.
    #[test]
    fn local_mac_follows_this_hosts_name() {
        assert_eq!(sidecar_local_mac_for("MacBook-Pro-14"), "mac-book");
        assert_eq!(sidecar_local_mac_for("Mac-mini"), "mac-mini");
        assert_eq!(sidecar_local_mac_for("mac-mini.tail9b57d2"), "mac-mini");
        assert_eq!(sidecar_local_mac_for("WCJY-Home2"), "mac-book");
    }

    #[test]
    fn test_escape_posix_shell_arg_plain() {
        assert_eq!(
            sidecar_remote_command("start", "iPad"),
            "~/bin/SidecarLauncher 'start' 'iPad'"
        );
        assert_eq!(
            sidecar_remote_command("start", "iPad Pro"),
            "~/bin/SidecarLauncher 'start' 'iPad Pro'"
        );
    }

    #[test]
    fn test_escape_posix_shell_arg_with_quotes() {
        assert_eq!(
            sidecar_remote_command("start", "Owner's iPad"),
            "~/bin/SidecarLauncher 'start' 'Owner'\\''s iPad'"
        );
    }

    #[test]
    fn test_escape_posix_shell_arg_unicode() {
        assert_eq!(
            sidecar_remote_command("start", "홍길동의 iPad"),
            "~/bin/SidecarLauncher 'start' '홍길동의 iPad'"
        );
    }

    #[test]
    fn test_escape_posix_shell_arg_command_injection_attempt() {
        assert_eq!(
            sidecar_remote_command("start", "iPad\"; rm -rf / ; #"),
            "~/bin/SidecarLauncher 'start' 'iPad\"; rm -rf / ; #'"
        );
        assert_eq!(
            sidecar_remote_command("`whoami`$(id)", "iPad"),
            "~/bin/SidecarLauncher '`whoami`$(id)' 'iPad'"
        );
    }
}
