import { useEffect, useId, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { getClusterJoinCommand, getClusterNodes, getNodeSessions, getNodeSessionOutput, nodeControlUnavailable, probeClusterNode, probeNodeBoot, stopNodeSession, type ClusterNode, type NodeSession, type ProviderObservation } from "../../api/clusterNodes";
import { ApiRequestError } from "../../api/httpClient";
import { StatusBadge } from "../common/StatusBadge";
import { FreshnessIndicator } from "../common/FreshnessIndicator";
import { nodePlatformLabel, nodeRoleLabel, runtimeModeLabel } from "../../lib/nodeLabels";
import { useNow } from "../../lib/useNow";

const reasons: Record<string, [string, string]> = {
  node_offline: ["노드 오프라인", "Node offline"],
  node_stale: ["노드 응답 지연", "Node heartbeat stale"],
  execution_evidence_missing: ["실행 검사 대기", "Execution probe pending"],
  execution_evidence_stale: ["실행 검사 만료", "Execution probe expired"],
  provider_not_probed: ["프로바이더 검사 없음", "Provider not probed"],
  provider_cli_unavailable: ["CLI 실행 불가", "CLI unavailable"],
  provider_credentials_missing: ["로컬 인증 설정 없음", "Local credentials missing"],
  intake_poller_stale: ["작업 수신 진행 확인 필요", "Intake progress stale"],
  trusted_forward_origin_missing: ["신뢰 전달 주소 미설정", "Trusted forwarding origin missing"],
  forward_origin_unreachable: ["전달 경로 연결 불가", "Forwarding origin unreachable"],
};

const probeErrors: Record<string, [string, string]> = {
  node_offline: ["노드 오프라인. 장비를 연결한 뒤 다시 검사하세요.", "Node offline. Reconnect the device and retry."],
  node_unregistered: ["등록되지 않은 장비입니다. 목록을 갱신하세요.", "Device not registered. Refresh the list."],
  untrusted_target: ["신뢰 전달 주소와 네트워크 설정을 확인하세요.", "Check the trusted forwarding address and network settings."],
  auth_failed: ["장비 간 인증에 실패했습니다. 연결 설정을 확인하세요.", "Node authentication failed. Check the connection settings."],
  unsupported: ["장비 서버를 업데이트한 뒤 다시 검사하세요.", "Update the device server to enable rechecks."],
  timeout: ["재검사 시간이 초과됐습니다. 연결을 확인하고 다시 시도하세요.", "Recheck timed out. Check connectivity and retry."],
  identity_mismatch: ["장비가 바뀌었습니다. 목록 갱신 후 다시 검사하세요.", "Device identity changed. Refresh the list and retry."],
  evidence_stale: ["새 관측이 없습니다. 잠시 뒤 다시 검사하세요.", "No new evidence. Retry shortly."],
  invalid_response: ["장비의 검사 결과가 올바르지 않습니다. 서버 버전을 확인하세요.", "Invalid check result. Check the device server version."],
  invalid_request: ["요청 정보가 잘못됐습니다. 목록을 갱신하세요.", "Invalid request. Refresh the device list."],
  unavailable: ["재검사 실패. 장비 연결을 확인하고 다시 시도하세요.", "Recheck failed. Check the connection and retry."],
};

function newer(a?: ProviderObservation | null, b?: ProviderObservation | null) {
  return a && (!b || a.observed_at_ms >= b.observed_at_ms) ? a : b;
}

function ProviderChecks({ node, now, stale, capacityAvailable, isKo }: {
  node: ClusterNode; now: number; stale: boolean; capacityAvailable: boolean; isKo: boolean;
}) {
  const tr = (ko: string, en: string) => isKo ? ko : en;
  const [last, setLast] = useState(node.provider_readiness);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const active = useRef<AbortController | null>(null);
  const observation = newer(last, node.provider_readiness);
  const probe = node.capabilities.execution_readiness;
  const reports = Object.entries(node.execution_readiness?.providers ?? {});
  const expired = !probe || probe.expires_at_ms <= now || stale || node.status !== "online";
  const ahead = observation && observation.observed_at_ms > (probe?.observed_at_ms ?? 0);
  useEffect(() => { setLast(prev => newer(prev, node.provider_readiness)); }, [node.provider_readiness]);
  useEffect(() => () => { active.current?.abort(); }, []);
  async function recheck() {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setPending(true);
    setError(null);
    const deadline = setTimeout(() => {
      if (controller.signal.aborted) return;
      controller.abort();
      active.current = null;
      setError("timeout");
      setPending(false);
    }, 13_000);
    controller.signal.addEventListener("abort", () => clearTimeout(deadline), { once: true });
    try {
      const result = await probeClusterNode(node, controller.signal);
      if (!controller.signal.aborted) setLast(prev => newer(prev, result));
    } catch (failure) {
      if (!controller.signal.aborted) {
        setError(failure instanceof ApiRequestError ? failure.serverCode ?? "unavailable" : "unavailable");
      }
    } finally {
      clearTimeout(deadline);
      if (!controller.signal.aborted) {
        active.current = null;
        setPending(false);
      }
    }
  }

  return <div className="space-y-2 text-xs">
    <div className="flex flex-wrap items-center gap-2">
      <button type="button" className="inline-flex min-h-11 items-center rounded-md border border-th-border px-3 text-th-text-secondary hover:bg-surface-subtle disabled:opacity-50"
        onClick={recheck} disabled={pending || stale} aria-busy={pending}>
        {pending ? tr("검사 중…", "Checking…") : tr("CLI·자격 재검사", "Recheck CLI & credentials")}
      </button>
      {observation && <span className="text-th-text-muted">{tr("마지막 검사", "Last check")} {new Date(observation.observed_at_ms).toLocaleTimeString()}
        {(observation.expires_at_ms <= now || stale || node.status !== "online") && tr(" · 만료", " · Expired")}</span>}
    </div>
    {error && <p role="alert" className="text-[var(--th-badge-amber-text)]">{(Object.hasOwn(probeErrors, error) ? probeErrors[error] : probeErrors.unavailable)[isKo ? 0 : 1]}</p>}
    <div aria-live="polite">{Object.entries(observation?.providers ?? {}).map(([provider, result]) => <p key={provider}>
      <strong>{provider}</strong> · {result.cli_usable ? "CLI " + (result.version ?? tr("사용 가능", "available"))
        : result.failure === "cli_missing" ? tr("CLI 미설치", "CLI not installed")
        : result.failure === "cli_timeout" ? tr("CLI 응답 시간 초과", "CLI timed out") : tr("CLI 실행 불가", "CLI unavailable")}
      {result.credential_present !== null && (result.credential_present ? tr(" · 로컬 자격 있음", " · Local credentials present")
        : tr(" · 로컬 인증 설정 없음. 장비에서 로그인하세요.", " · Local credentials missing. Sign in on the device."))}
    </p>)}</div>
    {reports.length === 0 && <p className="text-[var(--th-badge-amber-text)]">{tr("프로바이더 준비 상태 미확인", "Provider readiness unknown")}</p>}
    {reports.map(([provider, report]) => {
      const ready = report.eligible && !expired && !ahead;
      const reason = ahead ? tr("새 검사 반영 대기", "Awaiting heartbeat")
        : (expired ? ["execution_evidence_stale"] : report.reasons).map(key => reasons[key]?.[isKo ? 0 : 1] ?? key).join(" · ");
      return <div key={provider} className="flex flex-wrap gap-2 items-center">
        <strong>{provider}</strong><StatusBadge tone={ready && capacityAvailable ? "healthy" : "warning"}>{ready ? capacityAvailable ? tr("신규 실행 가능", "Ready for new work") : tr("실행 용량 대기", "Waiting for capacity") : tr("실행 보류", "Not ready")}</StatusBadge>
        <span>{reason}</span>
      </div>;
    })}
  </div>;
}

function JoinCommand({ id, isKo }: { id: string; isKo: boolean }) {
  const tr = (ko: string, en: string) => isKo ? ko : en;
  const join = useQuery({
    queryKey: ["cluster-join-command"], queryFn: ({ signal }) => getClusterJoinCommand(signal),
    retry: false, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  const [copyState, setCopyState] = useState<"copied" | "failed" | null>(null);
  const command = join.data?.command;
  async function copy() {
    if (!command) return;
    try {
      await navigator.clipboard.writeText(command);
      setCopyState("copied");
    } catch {
      setCopyState("failed");
    }
  }
  return <section id={id} aria-label={tr("장비 합류", "Join a device")} className="space-y-2 rounded-md border border-th-border-subtle p-3 text-xs">
    <p>{tr("이미 Tailnet에 연결되고 PostgreSQL 접근이 허용된 장비에서 실행하세요. Runner의 공급자 봇 자격은 agent-op 또는 로컬 환경에 미리 설정해야 합니다.",
      "Run this on a device already on the tailnet with PostgreSQL access. Provision the Runner's provider bot credentials locally through agent-op or the local environment first.")}</p>
    <p>{tr("이 명령에 비밀값은 없으며 토큰을 직접 입력하지 않습니다. Runner의 첫 heartbeat 이후 목록에 표시됩니다.",
      "The command includes no secrets and requires no manual token entry. The device appears after the Runner's first heartbeat.")}</p>
    <p>{tr("장비가 표시된 동일 PostgreSQL에 연결하는 Runner로 설정됐는지 먼저 확인하세요. 명령은 로컬 연결 설정을 바꾸지 않습니다.",
      "Confirm the device is configured as a Runner for the PostgreSQL shown below. The command does not change local connection settings.")}</p>
    {join.isFetching ? <p role="status">{tr("합류 명령 불러오는 중…", "Loading join command…")}</p> :
      join.isError ? <div className="space-y-1">
        <p role="alert">{tr("합류 명령을 불러오지 못했습니다. 리더 설정을 확인하세요.", "Could not load the join command. Check the leader configuration.")}</p>
        <button type="button" onClick={() => void join.refetch()} className="min-h-11 rounded-md border border-th-border px-3">{tr("다시 시도", "Retry")}</button>
      </div> : command && <>
        <pre className="overflow-auto whitespace-pre-wrap break-all rounded-md bg-th-input-bg p-2"><code>{command}</code></pre>
        <button type="button" onClick={copy} className="min-h-11 rounded-md border border-th-border px-3">{tr("명령 복사", "Copy command")}</button>
        {copyState === "copied" && <p role="status">{tr("명령을 복사했습니다.", "Command copied.")}</p>}
        {copyState === "failed" && <p role="alert">{tr("자동 복사에 실패했습니다. 위 명령을 선택해 복사하세요.", "Could not copy automatically. Select and copy the command above.")}</p>}
      </>}
  </section>;
}

export default function ClusterNodesPanel({ isKo }: { isKo: boolean }) {
  const tr = (ko: string, en: string) => isKo ? ko : en;
  const queryClient = useQueryClient();
  const nodes = useQuery({ queryKey: ["cluster-nodes"], queryFn: ({ signal }) => getClusterNodes(signal), refetchInterval: 5_000 });
  const sessions = useQuery({ queryKey: ["cluster-node-sessions"], queryFn: ({ signal }) => getNodeSessions(signal), refetchInterval: 5_000, enabled: Boolean(nodes.data?.cluster.enabled) });
  const [joinOpen, setJoinOpen] = useState(false);
  const joinId = useId();
  const [selected, setSelected] = useState<NodeSession | null>(null);
  const [confirmStop, setConfirmStop] = useState<string | null>(null);
  const now = useNow(1_000);
  const stale = nodes.isError || !nodes.dataUpdatedAt || now - nodes.dataUpdatedAt > 15_000;
  const selectedNode = nodes.data?.nodes.find(node => node.instance_id === selected?.instance_id);
  const canControlSelected = nodes.data?.cluster.enabled && selectedNode && !nodeControlUnavailable(selectedNode, nodes.data.cluster.local_instance_id, stale);
  const output = useQuery({
    queryKey: ["cluster-session-output", selected?.id],
    queryFn: ({ signal }) => getNodeSessionOutput(selected!.id, signal),
    enabled: Boolean(selected && canControlSelected), refetchInterval: 5_000, retry: false,
  });
  const stop = useMutation({ mutationFn: stopNodeSession, onSuccess: () => {
    setConfirmStop(null);
    void queryClient.invalidateQueries({ queryKey: ["cluster-node-sessions"] });
  } });

  return <section className="min-w-0 rounded-lg border border-th-border-subtle bg-th-bg-surface [overflow-wrap:anywhere]" aria-label={tr("실행 장비", "Execution devices")} data-testid="cluster-nodes-panel">
    <div className="flex flex-wrap items-center justify-between gap-3 border-b border-th-border-subtle px-4 py-4 sm:px-5">
      <div><h2 className="text-sm font-semibold text-th-text-primary">{tr("실행 장비", "Execution devices")}</h2>
        <p className="mt-1 text-xs text-th-text-muted">{tr("장비 연결과 실행 준비 상태를 따로 확인합니다. 5초마다 갱신합니다.", "Connectivity and execution readiness are separate. Refreshes every 5 seconds.")}</p></div>
      <div className="flex flex-wrap items-center gap-2">
        {nodes.data?.cluster.enabled && <button type="button" aria-expanded={joinOpen} aria-controls={joinOpen ? joinId : undefined}
          className="min-h-11 rounded-md border border-th-border px-3 text-xs" onClick={() => setJoinOpen(open => !open)}>
          {tr("+ 장비 추가", "+ Add device")}
        </button>}
        <FreshnessIndicator timestamp={nodes.dataUpdatedAt || null} staleAfterSeconds={15} criticalAfterSeconds={30} compact />
      </div>
    </div>
    <div className="min-w-0 space-y-4 p-4 sm:p-5">
      {joinOpen && nodes.data?.cluster.enabled && <JoinCommand id={joinId} isKo={isKo} />}
      {nodes.isPending && <p>{tr("노드 불러오는 중…", "Loading nodes…")}</p>}
      {nodes.isError && <p role="alert" className="text-[var(--th-badge-amber-text)]">{tr("노드 갱신 실패. 마지막 정보를 표시하며 제어를 잠시 중단합니다.", "Node refresh failed. Showing the last snapshot; controls are disabled.")}</p>}
      {nodes.data && !nodes.data.cluster.enabled && <p className="text-th-text-muted">{tr("이 컴퓨터 · 단독 운영", "This computer · Standalone")}</p>}
      {nodes.data?.cluster.enabled && nodes.data.nodes.length === 0 && <p>{tr("등록된 노드가 없습니다.", "No registered nodes.")}</p>}
      <div className="grid min-w-0 gap-4 xl:grid-cols-2">
        {nodes.data?.cluster.enabled && nodes.data.nodes.map(node => {
          const probe = node.capabilities.execution_readiness;
          const slots = node.capabilities.execution_capacity?.slots;
          const capacityAvailable = slots === undefined || (node.execution_occupied ?? slots) < slots;
          const controlReason = nodeControlUnavailable(node, nodes.data.cluster.local_instance_id, stale);
          const owned = sessions.data?.sessions.filter(s => s.instance_id === node.instance_id) ?? [];
          return <article key={node.instance_id} className="min-w-0 space-y-2 border-b border-th-border-subtle pb-4 last:border-b-0 xl:border-b-0 xl:pb-0 xl:even:border-l xl:even:border-th-border-subtle xl:even:pl-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-sm font-semibold [overflow-wrap:anywhere]">{node.hostname || node.instance_id}</h3>
              <StatusBadge tone={!stale && node.status === "online" ? "healthy" : "warning"}>
                {stale
                  ? tr("지연", "STALE")
                  : node.status === "online"
                    ? tr("온라인", "online")
                    : node.status === "offline"
                      ? tr("오프라인", "offline")
                      : (node.status ?? tr("미확인", "unknown"))}
              </StatusBadge>
            </div>
            {node.hostname && node.hostname !== node.instance_id && <p className="text-xs text-th-text-muted break-all">{node.instance_id}</p>}
            <p className="text-xs text-th-text-muted">{tr("현재 역할", "Current role")}: {nodeRoleLabel(node.effective_role, tr)} · {tr("기능 모드", "Feature mode")}: {runtimeModeLabel(probe?.runtime_profile, tr)}</p>
            <p className="text-xs text-th-text-muted">{probe ? `${nodePlatformLabel(probe.os, tr)} / ${probe.arch}` : tr("실행 정보 대기", "Awaiting execution evidence")}</p>
            <p className="text-xs">{tr("지원 백엔드", "Available backends")}: {probe?.backends.join(", ") || "—"}</p>
            <ProviderChecks key={probeNodeBoot(node) ?? "pending"} node={node} now={now} stale={stale} capacityAvailable={capacityAvailable} isKo={isKo} />
            <p className="text-xs text-th-text-muted">{tr("계정의 원격 인증·quota는 미검증입니다.", "Remote account authentication and quota are unverified.")}</p>
            <p className="text-xs">{tr("중앙 제어", "Central control")}: {node.instance_id === nodes.data.cluster.local_instance_id ? tr("현재 노드", "Local node") : !controlReason ? tr("인증·노드 식별 확인", "Authentication and node identity verified") : node.forwarding_diagnostics?.configured ? tr("전달 연결 확인 필요", "Forwarding connection requires verification") : tr("전달 설정 필요", "Forwarding configuration required")}</p>
            {node.forwarding_diagnostics?.configured && controlReason === "unreachable" && <p className="text-xs text-[var(--th-badge-amber-text)]">{node.forwarding_diagnostics.reachability_status}</p>}
            <p className="text-xs text-th-text-muted">{tr("전달 처리 중 디스패치", "Dispatch deliveries in progress")}: {node.active_dispatch_count ?? "—"}</p>
            <p className="text-xs">{tr("실행 중", "Executing")}: {node.execution_active ?? "—"} · {tr("예약 포함 점유 / 용량", "Occupied including reservations / capacity")}: {node.execution_occupied ?? "—"} / {node.capabilities.execution_capacity?.slots ?? "—"}</p>
            {sessions.isError && <p className="text-xs text-[var(--th-badge-amber-text)]">{tr("세션 소유권 갱신 실패", "Session ownership refresh failed")}</p>}
            {owned.slice(0, 20).map(session => <div key={session.id} className="border-t border-th-border pt-2 space-y-2">
              <p className="text-xs break-all">{session.name || session.session_key} · {session.provider} · {session.status}</p>
              <div className="flex flex-wrap gap-2">
                <button className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-md border border-th-border px-3 py-2 text-xs text-th-text-secondary hover:bg-surface-subtle disabled:opacity-50" type="button" disabled={Boolean(controlReason) || sessions.isError} onClick={() => setSelected(session)}>{tr("출력 보기", "View output")}</button>
                <button className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-md border border-th-border px-3 py-2 text-xs text-th-text-secondary hover:bg-surface-subtle disabled:opacity-50" type="button" disabled={Boolean(controlReason) || sessions.isError || stop.isPending} onClick={() => setConfirmStop(session.session_key)}>{tr("실행 중지", "Stop execution")}</button>
                {confirmStop === session.session_key && <><span className="text-xs self-center">{tr("이 세션의 실행을 중지합니다.", "Stop this session's execution.")}</span>
                  <button className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-md border border-th-border px-3 py-2 text-xs text-th-text-secondary hover:bg-surface-subtle disabled:opacity-50" type="button" disabled={Boolean(controlReason) || sessions.isError || stop.isPending} onClick={() => stop.mutate(session.session_key)}>{tr("중지 확인", "Confirm stop")}</button>
                  <button className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-md border border-th-border px-3 py-2 text-xs text-th-text-secondary hover:bg-surface-subtle disabled:opacity-50" type="button" onClick={() => setConfirmStop(null)}>{tr("닫기", "Dismiss")}</button></>}
              </div>
              {controlReason && <p className="text-xs text-[var(--th-badge-amber-text)]">{controlReason === "stale" ? tr("최신 노드 상태 확인 후 제어할 수 있습니다.", "Controls require a fresh node snapshot.") : controlReason === "offline" ? tr("오프라인 노드입니다.", "Node is offline.") : controlReason === "unreachable" ? tr("전달 경로의 인증과 대상 노드 확인이 필요합니다.", "Forwarding authentication and target identity must be verified.") : tr("신뢰할 전달 주소를 먼저 설정해야 합니다.", "Configure a trusted forwarding origin first.")}</p>}
            </div>)}
          </article>;
        })}
      </div>
      {stop.isError && <p role="alert" className="text-[var(--th-badge-amber-text)]">{stop.error.message}</p>}
      {selected && <div className="min-w-0 space-y-3 rounded-md border border-th-border-subtle bg-th-input-bg p-4" aria-label={tr("세션 출력", "Session output")}>
        <div className="flex flex-wrap items-center justify-between gap-2"><strong className="break-all">{selected.name || selected.session_key}</strong><button className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-md border border-th-border px-3 py-2 text-xs text-th-text-secondary hover:bg-surface-subtle disabled:opacity-50" type="button" onClick={() => setSelected(null)}>{tr("출력 닫기", "Close output")}</button></div>
        {!canControlSelected && <p role="status">{tr("소유 노드 상태를 다시 확인해야 합니다.", "Owner node status must be refreshed.")}</p>}
        {output.isError && <p role="alert" className="text-[var(--th-badge-amber-text)]">{output.error.message}</p>}
        {output.isFetching && !output.data && <p>{tr("출력 불러오는 중…", "Loading output…")}</p>}
        {output.data && <><p className="text-xs text-th-text-muted">{output.data.backend} · {output.data.output_format} · {new Date(output.data.captured_at_ms).toLocaleTimeString()}</p>
          {!output.data.available && <p>{output.data.unavailable_reason || tr("출력에 연결할 수 없습니다.", "Output is unavailable.")}</p>}
          <pre className="max-h-80 overflow-auto whitespace-pre-wrap break-words text-xs" style={{ overflowWrap: "anywhere" }}>{output.data.recent_output}</pre></>}
      </div>}
    </div>
  </section>;
}
