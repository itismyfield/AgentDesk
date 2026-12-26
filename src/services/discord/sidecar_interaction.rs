use crate::services::discord::text_reply;

use std::future::Future;
use std::io;
use std::process::{Output, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

pub(super) use super::picker_components::{ephemeral_reply, selected_string_value};
use super::{Data, Error, check_auth};

static SIDECAR_MACS: LazyLock<Vec<(String, String)>> =
    LazyLock::new(|| sidecar_hosts(&std::env::var("AGENTDESK_SIDECAR_HOSTS").unwrap_or_default()));

const SIDECAR_PENDING_TTL: Duration = Duration::from_secs(30 * 60);
const SIDECAR_ACTION_TIMEOUT: Duration = Duration::from_secs(20);
const SIDECAR_DEVICES_TIMEOUT: Duration = Duration::from_secs(8);

struct SidecarPending {
    mac: Option<String>,
    device: Option<String>,
    allowed_devices: Vec<String>,
    owner: serenity::UserId,
    channel: serenity::ChannelId,
    provider: crate::services::provider::ProviderKind,
    updated_at: Instant,
}

static SIDECAR_PENDING: LazyLock<dashmap::DashMap<serenity::MessageId, SidecarPending>> =
    LazyLock::new(dashmap::DashMap::new);

pub(in crate::services::discord) fn remember_sidecar_pending(
    message_id: serenity::MessageId,
    ctx: super::Context<'_>,
    mac: Option<String>,
    allowed_devices: Vec<String>,
) {
    SIDECAR_PENDING.retain(|_, entry| entry.updated_at.elapsed() <= SIDECAR_PENDING_TTL);
    SIDECAR_PENDING.insert(
        message_id,
        SidecarPending {
            mac,
            device: None,
            allowed_devices,
            owner: ctx.author().id,
            channel: ctx.channel_id(),
            provider: ctx.data().provider.clone(),
            updated_at: Instant::now(),
        },
    );
}

fn sidecar_hosts(configured: &str) -> Vec<(String, String)> {
    fn valid(value: &str) -> bool {
        value.len() <= 100
            && value
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    }

    let mut hosts = Vec::<(String, String)>::new();
    for entry in configured
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let Some((id, alias)) = entry.split_once('=') else {
            return Vec::new();
        };
        if !valid(id)
            || !valid(alias)
            || hosts.len() == 25
            || hosts.iter().any(|(host, previous)| {
                host.eq_ignore_ascii_case(id) || previous.eq_ignore_ascii_case(alias)
            })
        {
            return Vec::new();
        }
        hosts.push((id.to_owned(), alias.to_owned()));
    }
    hosts
}

fn local_mac<'a>(
    hosts: &'a [(String, String)],
    node: Option<&str>,
    macos: bool,
) -> Option<&'a str> {
    let node = node.filter(|_| macos)?;
    hosts
        .iter()
        .find(|(id, _)| id == node)
        .map(|(id, _)| id.as_str())
}

pub(in crate::services::discord) fn sidecar_local_mac() -> Option<&'static str> {
    local_mac(
        &SIDECAR_MACS,
        crate::services::cluster::node_registry::SELF_INSTANCE_ID
            .get()
            .map(String::as_str),
        cfg!(target_os = "macos"),
    )
}

fn sidecar_launcher(
    mac: &str,
    local_args: &[&str],
    remote_command: &str,
) -> Option<(Command, &'static str)> {
    if sidecar_local_mac() == Some(mac) {
        let bin = match std::env::var_os("AGENTDESK_SIDECAR_LAUNCHER") {
            Some(path) => {
                let path = std::path::PathBuf::from(path);
                if !path.is_absolute() {
                    return None;
                }
                path
            }
            None => dirs::home_dir()?.join("bin").join("SidecarLauncher"),
        };
        let mut c = sidecar_command(bin);
        c.args(local_args);
        return Some((c, "local"));
    }
    let (_, host) = SIDECAR_MACS.iter().find(|(id, _)| id == mac)?;
    let mut c = sidecar_command(if cfg!(windows) {
        "ssh.exe"
    } else {
        "/usr/bin/ssh"
    });
    c.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=3",
        "-o",
        "ServerAliveCountMax=3",
        host.as_str(),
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
            child.kill().await?;
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Sidecar command timed out",
            ))
        }
    }
}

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
    if !output.status.success() {
        return Vec::new();
    }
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

pub(in crate::services::discord) fn build_sidecar_components(
    devices: &[String],
    selected_mac: Option<&str>,
    selected_device: Option<&str>,
) -> Vec<serenity::CreateActionRow> {
    if SIDECAR_MACS.is_empty() {
        return Vec::new();
    }
    let local = sidecar_local_mac();
    let mac_menu = serenity::CreateSelectMenu::new(
        "sidecar:mac",
        serenity::CreateSelectMenuKind::String {
            options: SIDECAR_MACS
                .iter()
                .map(|(mac, _)| {
                    let label = if local == Some(mac.as_str()) {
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

    let mac_row = serenity::CreateActionRow::SelectMenu(mac_menu);
    if devices.is_empty() {
        return vec![mac_row];
    }
    let device_options = devices
        .iter()
        .map(|device| select_option(device, device, selected_device))
        .collect();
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
        mac_row,
        serenity::CreateActionRow::SelectMenu(device_menu),
        serenity::CreateActionRow::Buttons(vec![connect, disconnect]),
    ]
}

pub(super) fn is_sidecar_custom_id(custom_id: &str) -> bool {
    custom_id.starts_with("sidecar:")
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

    let Some(owner) = SIDECAR_PENDING
        .get(&message_id)
        .filter(|entry| {
            entry.channel == component.channel_id
                && entry.provider == data.provider
                && entry.updated_at.elapsed() <= SIDECAR_PENDING_TTL
        })
        .map(|entry| entry.owner)
    else {
        return ephemeral_reply(
            ctx,
            component,
            "이 Sidecar 패널이 만료됐습니다. `/sidecar`를 다시 실행하세요.",
        )
        .await;
    };

    if owner != user_id {
        return ephemeral_reply(ctx, component, "패널을 연 사용자만 조작할 수 있습니다.").await;
    }

    match action {
        "mac" => {
            let Some(mac) = selected_string_value(&component.data.kind) else {
                component
                    .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
                    .await?;
                return Ok(());
            };
            if !SIDECAR_MACS.iter().any(|(id, _)| id == &mac) {
                return ephemeral_reply(ctx, component, "등록되지 않은 Sidecar 호스트입니다.")
                    .await;
            }
            component
                .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
                .await?;
            if let Some(mut state) = SIDECAR_PENDING.get_mut(&message_id) {
                state.mac = Some(mac.clone());
                state.device = None;
                state.allowed_devices.clear();
                state.updated_at = Instant::now();
            }
            let devices = list_sidecar_devices_on(&mac).await;
            {
                let Some(mut state) = SIDECAR_PENDING.get_mut(&message_id) else {
                    return Ok(());
                };
                if state.mac.as_deref() != Some(mac.as_str()) {
                    return Ok(());
                }
                state.allowed_devices = devices.clone();
            }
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
            component
                .create_response(ctx, serenity::CreateInteractionResponse::Acknowledge)
                .await?;
            if let Some(value) = selected_string_value(&component.data.kind)
                && let Some(mut state) = SIDECAR_PENDING.get_mut(&message_id)
                && state.allowed_devices.contains(&value)
            {
                state.device = Some(value);
                state.updated_at = Instant::now();
            }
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
                .edit_response(ctx, text_reply::edit().content(body).components(Vec::new()))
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
                wait_for_sidecar_action("office", "connect", "ssh", || async {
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

    #[test]
    fn local_mac_requires_an_explicit_host_id_and_macos() {
        assert!(sidecar_hosts("").is_empty());
        for invalid in [
            "office",
            "desk=-V",
            "desk=a, Desk=b",
            "desk=a, lab=A",
            "desk=user@host",
        ] {
            assert!(sidecar_hosts(invalid).is_empty(), "{invalid}");
        }
        let hosts = sidecar_hosts("desk=office, backup=lab.example");
        assert_eq!(hosts[1], ("backup".to_owned(), "lab.example".to_owned()));
        assert_eq!(local_mac(&hosts, Some("desk"), true), Some("desk"));
        assert_eq!(local_mac(&hosts, Some("office"), true), None);
        assert_eq!(local_mac(&hosts, Some("desk"), false), None);
        assert_eq!(local_mac(&hosts, None, true), None);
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
