import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { Plus } from "lucide-react";
import { Fragment, useEffect, useId, useRef, useState } from "react";
import { type ClusterJoinInstructions, clusterJoinId, clusterJoinOrigin, getClusterJoinInstructions } from "../../api/clusterNodes";
import { startAccessDenied } from "../startActions";
import type { SettingsTr } from "./SettingsPanelTypes";
import { SettingsAction, SettingsNotice, SettingsTextField } from "./SettingsPrimitives";

const CODE_CLASS = "m-0 rounded-[var(--r-sm)] border border-[var(--line-soft)] p-3 font-mono text-xs leading-5 whitespace-pre-wrap [overflow-wrap:anywhere]";

function unavailableReason(status: ClusterJoinInstructions["status"] | undefined, tr: SettingsTr): string {
  if (status === "cluster_disabled") return tr("허브에서 공유 PostgreSQL과 클러스터를 켠 뒤 다시 열어 주세요.", "Enable the shared PostgreSQL database and cluster on the hub, then reopen this guide.");
  if (status === "tailnet_origin_unavailable") return tr("허브에 Tailnet 주소를 정해 주세요. 다른 컴퓨터에서 보고 있다면 등록된 주소와 같아야 해요.", "Configure the hub’s tailnet address. When viewing from another node, its trusted origin must match the hub’s registration.");
  if (status === "postgres_target_unavailable") return tr("공유 PostgreSQL이 Tailnet 주소나 루프백에서 듣고 있는지 확인할 수 없어요. DB를 새로 외부에 열지 말고 멈춰 주세요.", "The shared PostgreSQL database is not confirmed to listen on a tailnet or loopback address. Stop here rather than exposing the database.");
  return tr("지금 켜져 있는 허브를 확인하지 못했어요.", "No single online hub is confirmed.");
}

export function MachineJoinGuide({ tr, autoOpen = false, onAutoOpenConsumed }: { tr: SettingsTr; autoOpen?: boolean; onAutoOpenConsumed?: () => void }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const consumed = useRef(false);
  useEffect(() => {
    if (!autoOpen) { consumed.current = false; return; }
    if (consumed.current) return;
    consumed.current = true;
    setOpen(true);
    onAutoOpenConsumed?.();
  }, [autoOpen, onAutoOpenConsumed]);
  const [runnerId, setRunnerId] = useState("");
  const [runnerOrigin, setRunnerOrigin] = useState("");
  const [localPort, setLocalPort] = useState("");
  const guide: UseQueryResult<ClusterJoinInstructions> = useQuery({
    queryKey: ["cluster-join-instructions"],
    queryFn: ({ signal }) => getClusterJoinInstructions(signal),
    enabled: open,
    retry: false,
  });

  const ready = guide.data?.status === "ready" ? guide.data : null;
  const tunnel = ready?.postgres_tunnel;
  const suggested = ready?.postgres.port;
  const port = tunnel && localPort ? Number(localPort) : suggested;
  const invalidPort = tunnel && localPort && (!/^[1-9]\d{3,4}$/.test(localPort) || Number(localPort) < 1024 || Number(localPort) > 65535);
  const node = clusterJoinId.safeParse(runnerId.trim());
  const origin = clusterJoinOrigin.safeParse(runnerOrigin.trim());
  const command = ready && node.success && origin.success && node.data !== ready.hub_instance_id && origin.data.startsWith("https://")
    && origin.data !== ready.hub_tailnet_origin && !invalidPort
    ? ["agentdesk cluster join", ...Object.entries({
      "hub-id": ready.hub_instance_id,
      "hub-origin": ready.trusted_forward_origin,
      "runner-id": node.data,
      "runner-origin": origin.data,
      "pg-host": ready.postgres.host,
      "pg-port": port,
      "pg-database": ready.postgres.database,
    }).map(([name, value]) => `'--${name}=${value}'`), ...(ready.postgres_tunnel ? ["--pg-tunnel"] : [])].join(" ") : null;

  const steps = command && node.success && origin.success ? [
    ...(tunnel ? [[tr("먼저 새 컴퓨터에서 DB 터널을 열고 합류하는 동안 켜 두세요.", "First open the database tunnel on the new device and keep it open while joining."),
      tunnel.open_command.replace(`-L '127.0.0.1:${suggested}:`, `-L '127.0.0.1:${port}:`)]] : []),
    [tr("이 명령은 파일을 둔 Claude·Codex·agy 봇으로 러너를 시작해요. 이미 있는 설정 파일은 덮어쓰지 않아요.", "This command starts a runner with the Claude, Codex and agy bots from those files. It will not overwrite an existing configuration."), command],
    ...(tunnel ? [[tr("노드가 온라인이 되면 러너와 터널을 끄고, Windows에서는 이 명령으로 둘 다 자동 기동에 등록해요.", "Once the node is online, stop the runner and tunnel. On Windows, register both for automatic startup with this command."),
      tunnel.autostart_command.replace(`-DatabaseLocalPort ${suggested} `, `-DatabaseLocalPort ${port} `)]] : []),
    [tr("허브 운영자가 확인하고 적용할 설정이에요. 위 명령만으로는 허브의 신뢰 목록이 바뀌지 않아요.", "Forwarding draft for the hub operator to review and apply. Joining does not change the hub's trust list."), `cluster:\n  nodes:\n    ${JSON.stringify(node.data)}:\n      trusted_forward_origin: ${origin.data}\n      allow_private_forwarding: true`],
  ] : [];

  return (
    <div className="pt-3">
      <SettingsAction variant="ghost" className="-ml-2.5" icon={<Plus />} aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>
        {tr("컴퓨터 추가", "Add device")}
      </SettingsAction>
      {open ? (
        <section id={id} aria-label={tr("컴퓨터 추가 안내", "Device join instructions")} className="flex min-w-0 flex-col gap-4 pt-3 text-[13px] leading-5 break-keep">
          {guide.isFetching ? <SettingsNotice role="status">{tr("허브를 확인하는 중…", "Checking the hub…")}</SettingsNotice>
            : startAccessDenied(guide.error) ? <SettingsNotice role="alert" tone="err">{tr("연결 안내를 볼 권한이 없어요. 허브 운영자에게 권한을 확인해 주세요.", "You cannot access the join guide. Check permission with the hub operator.")}</SettingsNotice>
            : guide.isError ? <SettingsNotice role="alert" tone="err">{tr("안내를 불러오지 못했어요. 허브가 켜져 있는지, 운영자 권한이 있는지 확인해 주세요.", "Could not load the join instructions. Check the hub or your operator access.")}</SettingsNotice>
            : !ready ? <SettingsNotice role="status">{unavailableReason(guide.data?.status, tr)}</SettingsNotice>
            : (
              <>
                <p className="m-0">{tr("허브", "Hub")} <strong className="font-medium">{ready.hub_instance_id}</strong> · <code className="font-mono text-xs [overflow-wrap:anywhere]">{ready.hub_tailnet_origin}</code></p>
                <p className="m-0 text-[var(--fg-dim)]">{tr("새 컴퓨터를 같은 Tailnet에 연결하고 AgentDesk를 설치한 뒤 아래 칸을 채워 주세요.", "Connect the new device to the same tailnet and install AgentDesk, then fill in these fields.")}</p>
                <div className="grid gap-3 sm:grid-cols-2">
                  <SettingsTextField label={tr("새 컴퓨터 ID", "New device ID (unused)")} maxLength={255} value={runnerId} onChange={(event) => setRunnerId(event.target.value)} autoComplete="off" />
                  <SettingsTextField label={tr("새 컴퓨터의 Tailscale Serve HTTPS 주소", "New device's Tailscale Serve HTTPS origin")} type="url" maxLength={300} value={runnerOrigin} onChange={(event) => setRunnerOrigin(event.target.value)} autoComplete="off" />
                </div>
                <p className="m-0 text-[var(--fg-dim)]">{tr("승인받은 봇 열쇠 파일 세 개를 새 컴퓨터의 런타임 폴더에 직접 두세요: ", "Place the three approved bot credential files in the new device's runtime root yourself: ")}<code>credential/claude_bot_token</code>, <code>credential/codex_bot_token</code>, <code>credential/antigravity_bot_token</code>. {ready.postgres_tunnel
                  ? tr("저장한 설정과 파일로만 시작하니 사용자 환경 변수 AGENTDESK_TOKEN과 DATABASE_URL을 지워 주세요.", "The runner starts only from saved settings and files, so remove AGENTDESK_TOKEN and DATABASE_URL from the user environment.")
                  : tr("DB 로그인 정보는 새 컴퓨터의 DATABASE_URL 환경 변수에만 넣어 주세요. AGENTDESK_TOKEN이 있으면 파일 대신 그 봇 하나로만 시작하니 지워 주세요.", "Supply the database login only through DATABASE_URL on the new device. If AGENTDESK_TOKEN is set, the runner starts that one bot without the files; remove it to start all three.")}</p>
                {tunnel && (
                  <div className="flex min-w-0 flex-col gap-2">
                    <p className="m-0">{tr("새 컴퓨터에서 터널을 열기 전에 아래 명령 중 하나로 빈 포트를 확인해 주세요. Windows와 WSL을 함께 쓰면 서로 다른 번호를 쓰세요.", "Before opening the tunnel, run one command on the new device to find a free port. Use different ports for Windows and WSL.")}</p>
                    <span>Windows · PowerShell</span>
                    <code className={CODE_CLASS}>{String.raw`.\scripts\install-windows-runtime-task.ps1 -FindDatabaseLocalPort`}</code>
                    <span>WSL · Linux</span>
                    <code className={CODE_CLASS}>{`perl -MIO::Socket::INET -E 'for (${suggested}..65535) { next unless IO::Socket::INET->new(LocalAddr=>"127.0.0.1:$_",Listen=>1); say; exit } die "No free port"'`}</code>
                    <SettingsTextField label={tr("확인한 로컬 포트", "Local port on the new device")} inputMode="numeric" autoComplete="off"
                      placeholder={String(suggested)} value={localPort} onChange={(event) => setLocalPort(event.target.value.trim())}
                      hint={tr(`비워 두면 ${suggested}번을 사용해요.`, `Leave blank to use ${suggested}.`)}
                      error={invalidPort ? tr("1024부터 65535 사이의 정수를 입력해 주세요.", "Enter a whole number from 1024 to 65535.") : undefined} />
                  </div>
                )}
                {steps.map(([text, code]) => (
                  <Fragment key={text}>
                    <p className="m-0">{text}</p>
                    <pre className={CODE_CLASS}>{code}</pre>
                  </Fragment>
                ))}
              </>
            )}
        </section>
      ) : null}
    </div>
  );
}
