import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { Plus } from "lucide-react";
import { useId, useState } from "react";
import { type ClusterJoinInstructions, clusterJoinId, clusterJoinOrigin, getClusterJoinInstructions } from "../../api/clusterNodes";
import type { SettingsTr } from "./SettingsPanelTypes";
import { SettingsAction, SettingsNotice, SettingsTextField } from "./SettingsPrimitives";

const CODE_CLASS = "m-0 overflow-auto rounded-[var(--r-sm)] border border-[var(--line-soft)] p-3 font-mono text-xs leading-5 whitespace-pre";

function unavailableReason(status: ClusterJoinInstructions["status"] | undefined, tr: SettingsTr): string {
  if (status === "cluster_disabled") return tr("허브에서 공유 PostgreSQL과 클러스터를 켠 뒤 다시 열어 주세요.", "Enable the shared PostgreSQL database and cluster on the hub, then reopen this guide.");
  if (status === "tailnet_origin_unavailable") return tr("허브에 Tailnet 주소를 정해 주세요. 다른 컴퓨터에서 보고 있다면 등록된 주소와 같아야 해요.", "Configure the hub’s tailnet address. When viewing from another node, its trusted origin must match the hub’s registration.");
  if (status === "postgres_target_unavailable") return tr("공유 PostgreSQL을 확인할 수 없어요. 루프백 터널 합류는 아직 지원하지 않으므로 DB를 새로 외부에 열지 말고 멈춰 주세요.", "No supported shared PostgreSQL target is confirmed. Loopback tunnel joins are not supported yet. Stop here rather than exposing the database.");
  return tr("지금 켜져 있는 허브를 확인하지 못했어요.", "No single online hub is confirmed.");
}

export function MachineJoinGuide({ tr }: { tr: SettingsTr }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [runnerId, setRunnerId] = useState("");
  const [runnerOrigin, setRunnerOrigin] = useState("");
  const guide: UseQueryResult<ClusterJoinInstructions> = useQuery({
    queryKey: ["cluster-join-instructions"],
    queryFn: ({ signal }) => getClusterJoinInstructions(signal),
    enabled: open,
    retry: false,
  });

  const ready = guide.data?.status === "ready" ? guide.data : null;
  const node = clusterJoinId.safeParse(runnerId.trim());
  const origin = clusterJoinOrigin.safeParse(runnerOrigin.trim());
  const command = ready && node.success && origin.success && node.data !== ready.hub_instance_id && origin.data.startsWith("https://")
    && origin.data !== ready.hub_tailnet_origin
    ? ["agentdesk cluster join", ...Object.entries({
      "hub-id": ready.hub_instance_id,
      "hub-origin": ready.trusted_forward_origin,
      "runner-id": node.data,
      "runner-origin": origin.data,
      "pg-host": ready.postgres.host,
      "pg-port": ready.postgres.port,
      "pg-database": ready.postgres.database,
    }).map(([name, value]) => `'--${name}=${value}'`)].join(" ") : null;

  return (
    <div className="pt-3">
      <SettingsAction variant="ghost" className="-ml-2.5" icon={<Plus />} aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>
        {tr("컴퓨터 추가", "Add device")}
      </SettingsAction>
      {open ? (
        <section id={id} aria-label={tr("컴퓨터 추가 안내", "Device join instructions")} className="flex min-w-0 flex-col gap-4 pt-3 text-[13px] leading-5 break-keep">
          {guide.isFetching ? <SettingsNotice role="status">{tr("허브를 확인하는 중…", "Checking the hub…")}</SettingsNotice>
            : guide.isError ? <SettingsNotice role="alert" tone="err">{tr("안내를 불러오지 못했어요. 허브가 켜져 있는지, 운영자 권한이 있는지 확인해 주세요.", "Could not load the join instructions. Check the hub or your operator access.")}</SettingsNotice>
            : !ready ? <SettingsNotice role="status">{unavailableReason(guide.data?.status, tr)}</SettingsNotice>
            : (
              <>
                <p className="m-0">{tr("허브", "Hub")} <strong className="font-medium">{ready.hub_instance_id}</strong> · <code className="font-mono text-xs [overflow-wrap:anywhere]">{ready.hub_tailnet_origin}</code></p>
                <p className="m-0 text-[var(--fg-dim)]">{tr("새 컴퓨터를 같은 Tailnet에 연결하고 AgentDesk를 설치한 뒤, 새 ID와 그 컴퓨터의 Tailscale Serve HTTPS 주소를 넣어 주세요.", "Connect the new device to the same tailnet and install AgentDesk. Enter its unused node ID and its own Tailscale Serve HTTPS origin.")}</p>
                <div className="grid gap-3 sm:grid-cols-2">
                  <SettingsTextField label={tr("새 컴퓨터 ID", "New device ID")} maxLength={255} value={runnerId} onChange={(event) => setRunnerId(event.target.value)} autoComplete="off" />
                  <SettingsTextField label={tr("새 컴퓨터 HTTPS 주소", "New device HTTPS origin")} type="url" maxLength={300} value={runnerOrigin} onChange={(event) => setRunnerOrigin(event.target.value)} autoComplete="off" />
                </div>
                <p className="m-0 text-[var(--fg-dim)]">{tr("공유 DB와 Discord 로그인 정보는 새 컴퓨터에서만 준비해 주세요. 로컬 금고(예: agent-op)에서 꺼내 ", "Provision shared DB and Discord REST credentials on the new device only. Use your local vault (for example agent-op) to supply ")}<code>DATABASE_URL</code>{tr("과 ", " and ")}<code>AGENTDESK_TOKEN</code>{tr(" 환경 변수로만 넘겨요.", " through the local environment only.")}</p>
                {command && node.success && origin.success ? (
                  <>
                    <p className="m-0">{tr("이 명령은 단일 봇으로 러너를 시작해요. Windows에서 제공자 셋으로 합류하거나 재부팅 뒤 자동 기동하려면 아직 준비가 더 필요해요. 이미 있는 설정 파일은 덮어쓰지 않아요.", "This command starts a single-bot runner. Windows joins using all three providers and automatic startup after reboot need further setup. It will not overwrite an existing configuration.")}</p>
                    <pre className={CODE_CLASS}>{command}</pre>
                    <p className="m-0">{tr("허브 운영자가 확인하고 적용할 설정이에요. 위 명령만으로는 허브의 신뢰 목록이 바뀌지 않아요.", "Forwarding draft for the hub operator to review and apply. Joining does not change the hub's trust list.")}</p>
                    <pre className={CODE_CLASS}>{`cluster:\n  nodes:\n    ${JSON.stringify(node.data)}:\n      trusted_forward_origin: ${origin.data}\n      allow_private_forwarding: true`}</pre>
                  </>
                ) : null}
              </>
            )}
        </section>
      ) : null}
    </div>
  );
}
