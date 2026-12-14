import { useId, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { getClusterJoinInstructions } from "../../api/clusterNodes";

const runnerConfig = `database:
  enabled: true
cluster:
  enabled: true
  instance_id: runner-example
  role: runner
  runtime_profile: runner
  api_base_url: https://runner.example-tailnet.ts.net
  intake_routing:
    enabled: true
    mode: enforce`;

const shell = [
  "(",
  "  set +x",
  '  DATABASE_URL="$(agent-op read "${AGENTDESK_DATABASE_URL_REF:?}" 2>/dev/null)" || exit',
  '  case "$DATABASE_URL" in postgres://*|postgresql://*) ;; *) exit 1 ;; esac',
  "  export DATABASE_URL",
  "  exec agentdesk dcserver",
  ")",
].join("\n");

const powershell = [
  'if (-not $env:AGENTDESK_DATABASE_URL_REF) { throw "Local database reference not set" }',
  '$connection = & agent-op read $env:AGENTDESK_DATABASE_URL_REF 2>$null',
  'if ($LASTEXITCODE -ne 0 -or $connection -notmatch "^postgres(ql)?://") { throw "Local database lookup failed" }',
  '$previous = $env:DATABASE_URL',
  'try {',
  '  $env:DATABASE_URL = $connection',
  '  agentdesk.exe dcserver',
  '} finally {',
  '  $env:DATABASE_URL = $previous',
  '  Remove-Variable connection, previous',
  '}',
].join("\n");

export function ClusterJoinGuide({ isKo }: { isKo: boolean }) {
  const tr = (ko: string, en: string) => isKo ? ko : en;
  const id = useId();
  const [open, setOpen] = useState(false);
  const guide = useQuery({
    queryKey: ["cluster-join-instructions"],
    queryFn: ({ signal }) => getClusterJoinInstructions(signal),
    enabled: open,
    retry: false,
  });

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
        : guide.data?.status !== "ready" ? <p role="status">{tr("현재 온라인 허브를 확인할 수 없습니다.", "No single online hub is confirmed.")}</p>
        : <>
          <p>{tr("허브", "Hub")}: <strong>{guide.data.hub_instance_id}</strong> · <code className="break-all">{guide.data.hub_tailnet_origin}</code></p>
          <ol className="list-decimal space-y-2 pl-5">
            <li>{tr("새 장비를 허브와 같은 Tailnet에 연결하세요. 해당 OS의 검증된 AgentDesk 릴리스를 설치한 뒤 ", "Connect the new device to the hub’s tailnet. Install the verified AgentDesk release for its OS, then run ")}<code>agentdesk init</code>{tr("을 실행하세요.", ".")}</li>
            <li>
              {tr("예시의 ID와 주소를 새 장비 값으로 바꾸세요. 허브의 ", "Replace the sample ID and address with this device’s values. Set ")}<code>cluster.nodes.&lt;id&gt;.trusted_forward_origin</code>{tr("에 같은 HTTPS 실행 노드 주소를 등록하고, Tailnet의 사설 주소에는 ", " to that same runner HTTPS origin on the hub. For private tailnet addresses also set ")}<code>allow_private_forwarding: true</code>{tr("를 지정하세요.", ".")}
              <pre className="mt-1 overflow-auto whitespace-pre rounded bg-th-input-bg p-2">{runnerConfig}</pre>
            </li>
            <li>
              {tr("공유 DB 연결 참조는 새 장비의 로컬 환경에 설정하고, Discord REST와 제공자 인증도 장비에서만 준비하세요. 브라우저에 입력할 값은 없습니다.", "Set the shared database reference in the new device’s local environment and provision Discord REST and provider credentials on that device only. Do not paste anything into the browser.")}
              <p className="mt-1"><code>AGENTDESK_DATABASE_URL_REF</code>: {tr("로컬 금고의 참조 이름 (DB 접속 문자열 아님)", "local vault reference, not the database connection string")}</p>
              <details className="mt-1">
                <summary>macOS / Linux</summary>
                <pre className="overflow-auto whitespace-pre rounded bg-th-input-bg p-2">{shell}</pre>
              </details>
              <details className="mt-1">
                <summary>Windows / PowerShell</summary>
                <pre className="overflow-auto whitespace-pre rounded bg-th-input-bg p-2">{powershell}</pre>
              </details>
            </li>
            <li>{tr("실행 노드가 시작해 첫 하트비트를 보내면 이 목록에 나타납니다. 그 뒤 해당 장비에서 CLI를 재검사하세요.", "After the runner starts and sends its first heartbeat, it appears in this list. Then recheck its provider CLIs.")}</li>
          </ol>
        </>}
    </section>}
  </div>;
}
