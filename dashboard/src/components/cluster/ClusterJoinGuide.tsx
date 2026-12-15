import { useId, useState } from "react";
import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { type ClusterJoinInstructions, clusterJoinId, clusterJoinOrigin, getClusterJoinInstructions } from "../../api/clusterNodes";

export function ClusterJoinGuide({ isKo }: { isKo: boolean }) {
  const tr = (ko: string, en: string) => isKo ? ko : en;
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

  return <div className="space-y-3">
    <button type="button" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}
      className="inline-flex min-h-11 items-center rounded-md border border-th-border px-3 text-xs text-th-text-secondary hover:bg-surface-subtle">
      {tr("+ 장비 추가", "+ Add device")}
    </button>
    {open && <section id={id} aria-label={tr("장비 합류 안내", "Device join instructions")}
      className="space-y-3 rounded-md border border-th-border-subtle p-4 text-xs">
      {guide.isFetching ? <p role="status">{tr("허브 확인 중…", "Checking the hub…")}</p>
        : guide.isError ? <p role="alert">{tr("합류 안내를 불러오지 못했습니다. 허브나 운영자 권한을 확인하세요.", "Could not load the join instructions. Check the hub or your operator access.")}</p>
        : guide.data?.status === "cluster_disabled" ? <p role="status">
          {tr("허브에서 공유 PostgreSQL과 클러스터를 활성화한 뒤 이 안내를 다시 여세요.", "Enable the shared PostgreSQL database and cluster on the hub, then reopen this guide.")}
        </p>
        : guide.data?.status === "tailnet_origin_unavailable" ? <p role="status">
          {tr("허브에 Tailnet 주소를 설정하세요. 다른 노드에서 보는 경우 신뢰 전달 주소도 등록 정보와 일치해야 합니다.", "Configure the hub’s tailnet address. When viewing from another node, its trusted origin must match the hub’s registration.")}
        </p>
        : guide.data?.status === "postgres_target_unavailable" ? <p role="status">
          {tr("새 장비에서 사용할 공유 PostgreSQL의 TCP 주소와 DB명을 확인할 수 없습니다.", "No shared PostgreSQL TCP host and database name are available for the new device.")}
        </p>
        : !ready ? <p role="status">{tr("현재 온라인 허브를 확인할 수 없습니다.", "No single online hub is confirmed.")}</p>
        : <>
          <p>{tr("허브", "Hub")}: <strong>{ready.hub_instance_id}</strong> · <code className="break-all">{ready.hub_tailnet_origin}</code></p>
          <p>{tr("새 장비를 같은 Tailnet에 연결하고 AgentDesk를 설치하세요. 이 장비의 새 ID와 Tailscale Serve HTTPS 주소를 입력하세요.", "Connect the new device to the same tailnet and install AgentDesk. Enter its unused node ID and its own Tailscale Serve HTTPS origin.")}</p>
          <label className="block">
            {tr("새 장비 ID", "New device ID")}
            <input className="block w-full rounded border border-th-border bg-th-input-bg p-2" type="text" maxLength={255}
              value={runnerId} onChange={event => setRunnerId(event.target.value)} autoComplete="off" />
          </label>
          <label className="block">
            {tr("새 장비 HTTPS 주소", "New device HTTPS origin")}
            <input className="block w-full rounded border border-th-border bg-th-input-bg p-2" type="url" maxLength={300}
              value={runnerOrigin} onChange={event => setRunnerOrigin(event.target.value)} autoComplete="off" />
          </label>
          <p>{tr("새 장비에서만 공유 DB 자격과 Discord REST 자격을 준비하세요. 로컬 금고(예: agent-op)의 값은 각각 ", "Provision shared DB and Discord REST credentials on the new device only. Use your local vault (for example agent-op) to supply ")}<code>DATABASE_URL</code>{tr("과 ", " and ")}<code>AGENTDESK_TOKEN</code>{tr(" 환경 변수로만 전달하세요.", " through the local environment only.")}</p>
          {command && node.success && origin.success && <>
            <p>{tr("새 장비에서 실행하면 러너를 시작하고, 기존 설정 파일은 덮어쓰지 않습니다.", "Run on the new device to start the runner. It will not overwrite an existing configuration.")}</p>
            <pre className="overflow-auto whitespace-pre rounded bg-th-input-bg p-2">{command}</pre>
            <p>{tr("허브 운영자가 확인한 뒤 적용할 전달 설정 초안입니다. 합류 명령은 허브의 신뢰 목록을 바꾸지 않습니다.", "Forwarding draft for the hub operator to review and apply. Joining does not change the hub's trust list.")}</p>
            <pre className="overflow-auto whitespace-pre rounded bg-th-input-bg p-2">{`cluster:\n  nodes:\n    ${JSON.stringify(node.data)}:\n      trusted_forward_origin: ${origin.data}\n      allow_private_forwarding: true`}</pre>
          </>}
        </>}
    </section>}
  </div>;
}
