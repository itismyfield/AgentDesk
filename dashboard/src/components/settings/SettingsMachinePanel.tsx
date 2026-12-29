import { useQuery } from "@tanstack/react-query";
import { AlertTriangle, RefreshCw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { getNodeSessions } from "../../api/clusterNodes";
import { startAccessDenied } from "../startActions";
import { useNow } from "../../lib/useNow";
import { CardSkeleton } from "../common/KitPrimitives";
import { MachineJoinGuide } from "./MachineJoinGuide";
import { MachineSessions, NODE_SESSIONS_QUERY_KEY } from "./MachineSessions";
import { SettingsMachineCard } from "./SettingsMachineCard";
import {
  MACHINE_CLOCK_INTERVAL_MS, MACHINE_REFRESH_INTERVAL_MS, MACHINE_SNAPSHOT_MAX_AGE_MS,
  machineRole, machinesNeedingAttention,
} from "./SettingsMachineModel";
import { SettingsAction, SettingsNotice, SettingsSectionHead } from "./SettingsPrimitives";
import { useMachineNodes } from "./useMachineNodes";

export function SettingsMachinePanel({ isKo, autoOpenGuide = false, onAutoOpenConsumed }: { isKo: boolean; autoOpenGuide?: boolean; onAutoOpenConsumed?: () => void }) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const nodes = useMachineNodes();
  useEffect(() => {
    if (autoOpenGuide && nodes.isError) onAutoOpenConsumed?.();
  }, [autoOpenGuide, nodes.isError, onAutoOpenConsumed]);
  const now = useNow(MACHINE_CLOCK_INTERVAL_MS);
  const [open, setOpen] = useState<ReadonlySet<string>>(() => new Set());
  const stale = nodes.isError || !nodes.dataUpdatedAt || now - nodes.dataUpdatedAt >= MACHINE_SNAPSHOT_MAX_AGE_MS;
  const cluster = nodes.data?.cluster;
  const machines = cluster?.enabled ? [...(nodes.data?.nodes ?? [])].sort((a, b) => {
    const hubOrder = Number(machineRole(b.effective_role) === "Hub") - Number(machineRole(a.effective_role) === "Hub");
    return hubOrder || (a.hostname || a.instance_id).localeCompare(b.hostname || b.instance_id);
  }) : [];
  const sessions = useQuery({
    queryKey: NODE_SESSIONS_QUERY_KEY,
    queryFn: ({ signal }) => getNodeSessions(signal),
    refetchInterval: MACHINE_REFRESH_INTERVAL_MS,
    enabled: Boolean(cluster?.enabled) && open.size > 0,
  });
  const offline = machinesNeedingAttention(nodes.data, now);
  const checked = nodes.dataUpdatedAt ? new Date(nodes.dataUpdatedAt).toLocaleTimeString(tr("ko-KR", "en-US"), { hour: "numeric", minute: "2-digit" }) : null;
  const summary = !cluster?.enabled ? null
    : stale ? tr(`${checked} 정보`, `As of ${checked}`)
    : offline > 0 ? tr(`${machines.length}대 중 ${offline}대 꺼짐`, `${offline} of ${machines.length} offline`)
    : tr(`${machines.length}대 켜짐`, `${machines.length} online`);

  const toggle = (id: string) => setOpen((current) => {
    const next = new Set(current);
    if (!next.delete(id)) next.add(id);
    return next;
  });

  return (
    <section className="min-w-0" data-testid="settings-machine-panel" aria-label={tr("컴퓨터", "Machines")}>
      <SettingsSectionHead
        title={tr("컴퓨터", "Machines")}
        description={summary}
        actions={
          <SettingsAction
            variant="ghost"
            disabled={nodes.isFetching}
            onClick={() => void nodes.refetch()}
            icon={<RefreshCw />}
            aria-label={tr("컴퓨터 상태 새로고침", "Refresh machines")}
          />
        }
      />
      {nodes.isPending ? <CardSkeleton label={tr("컴퓨터 정보를 불러오는 중…", "Loading machine details…")} rows={2} /> : null}
      {nodes.isError ? (
        <SettingsNotice role="alert" tone="err" icon={<AlertTriangle size={15} />} className="mt-3">
          {startAccessDenied(nodes.error)
            ? tr("컴퓨터 정보를 볼 권한이 없어요. 운영자에게 연결 권한을 확인해 주세요.", "You cannot access machines. Check connection permission with the operator.")
            : nodes.data
            ? tr("컴퓨터 상태를 새로 받지 못해 마지막 정보를 보여 줘요. 지금은 조작할 수 없어요.", "Machine refresh failed. Showing the last snapshot; controls are disabled.")
            : tr("컴퓨터 정보를 불러오지 못했어요. 서버 연결을 확인한 뒤 다시 시도해 주세요.", "Unable to load machines. Check the server connection and retry.")}
        </SettingsNotice>
      ) : null}
      {cluster && !cluster.enabled ? (
        <SettingsNotice role="status" className="mt-3">{tr("이 컴퓨터 한 대로만 쓰고 있어요.", "This server runs on this computer only.")}</SettingsNotice>
      ) : null}
      {cluster?.enabled && machines.length === 0 ? (
        <SettingsNotice role="status" className="mt-3">{tr("등록된 컴퓨터가 없어요. 컴퓨터가 연결 신호를 보내면 여기에 나타나요.", "No registered machines. Connected devices appear here after reporting a heartbeat.")}</SettingsNotice>
      ) : null}
      {nodes.data?.session_owner_error ? (
        <SettingsNotice role="status" tone="warn" icon={<AlertTriangle size={15} />} className="mt-3">
          {tr("활성 세션 수를 확인하지 못했어요.", "Active session counts are unavailable.")}
        </SettingsNotice>
      ) : null}
      {machines.map((node) => (
        <SettingsMachineCard
          key={node.instance_id}
          node={node}
          localId={cluster?.local_instance_id}
          leaseTtlSeconds={cluster?.lease_ttl_secs}
          heartbeatSeconds={cluster?.heartbeat_interval_secs}
          stale={stale}
          sessionCountsUnavailable={Boolean(nodes.data?.session_owner_error)}
          now={now}
          tr={tr}
          open={open.has(node.instance_id)}
          onToggle={() => toggle(node.instance_id)}
        >
          <MachineSessions
            node={node}
            sessions={sessions.data?.sessions.filter((session) => session.instance_id === node.instance_id) ?? []}
            failed={sessions.isError}
            localId={cluster?.local_instance_id}
            stale={stale}
            tr={tr}
          />
        </SettingsMachineCard>
      ))}
      {nodes.data && !startAccessDenied(nodes.error) ? <MachineJoinGuide tr={tr} autoOpen={autoOpenGuide && !nodes.isError} onAutoOpenConsumed={onAutoOpenConsumed} /> : null}
    </section>
  );
}
