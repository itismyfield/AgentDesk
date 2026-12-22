import type { ReactNode } from "react";
import { nodeControlUnavailable, probeNodeBoot, type ClusterNode } from "../../api/clusterNodes";
import { nodePlatformLabel, nodeRoleLabel, runtimeModeLabel } from "../../lib/nodeLabels";
import { Cap } from "../common/KitPrimitives";
import { MachineProviderChecks } from "./MachineProviderChecks";
import { machineApiOrigin, machineConnection, machineOnline } from "./SettingsMachineModel";
import { SettingsMachineResources } from "./SettingsMachineResources";
import type { SettingsTr } from "./SettingsPanelTypes";
import { DetailItem, DetailList, DetailSection, SettingsDisclosure } from "./SettingsPrimitives";
import { useMachineResourceHistory } from "./useMachineResourceHistory";

export function machineTimestamp(value: string | number | null | undefined, tr: SettingsTr): string {
  if (value == null) return tr("미확인", "Unknown");
  const date = new Date(value);
  return Number.isFinite(date.getTime()) ? date.toLocaleString(tr("ko-KR", "en-US")) : tr("미확인", "Unknown");
}

interface MachineProps {
  node: ClusterNode;
  localId?: string | null;
  leaseTtlSeconds?: number | null;
  heartbeatSeconds?: number | null;
  stale: boolean;
  sessionCountsUnavailable: boolean;
  now: number;
  tr: SettingsTr;
  children?: ReactNode;
}

export function SettingsMachineCard({ open, onToggle, ...machine }: MachineProps & { open: boolean; onToggle: () => void }) {
  const { node, localId, leaseTtlSeconds, stale, now, tr } = machine;
  const connection = machineConnection(node, localId, stale, now, leaseTtlSeconds, tr);
  const slots = node.capabilities.execution_capacity?.slots;
  const occupied = node.execution_occupied;
  const load = connection.tone === "err" || connection.tone === "neutral" || occupied == null ? null
    : slots == null ? tr(`실행 중 ${occupied}`, `${occupied} running`) : tr(`실행 중 ${occupied}/${slots}`, `${occupied}/${slots} running`);
  return (
    <SettingsDisclosure
      as="article"
      testId={`machine-node-${node.instance_id}`}
      tone={connection.tone}
      name={node.hostname || node.instance_id}
      meta={`${nodeRoleLabel(node.effective_role, tr)} · ${connection.label}`}
      value={load ? <span className="text-[var(--fg-dim)]">{load}</span> : null}
      open={open}
      onToggle={onToggle}
    >
      <MachineDetail {...machine} connectionDetail={connection.detail} />
    </SettingsDisclosure>
  );
}

function MachineDetail({ node, localId, leaseTtlSeconds, heartbeatSeconds, stale, sessionCountsUnavailable, now, tr, connectionDetail, children }: MachineProps & { connectionDetail: string }) {
  const history = useMachineResourceHistory(node.instance_id);
  const online = !stale && machineOnline(node, now, leaseTtlSeconds);
  const probe = node.capabilities.execution_readiness;
  const forwarding = node.forwarding_diagnostics;
  const unknown = tr("미확인", "Unknown");
  const timing = [
    heartbeatSeconds != null ? tr(`${heartbeatSeconds}초마다`, `every ${heartbeatSeconds}s`) : null,
    leaseTtlSeconds != null ? tr(`${leaseTtlSeconds}초 넘게 끊기면 오프라인`, `offline after ${leaseTtlSeconds}s`) : null,
  ].filter(Boolean).join(", ");
  return (
    <>
      <Cap className="-mb-3 block break-keep">{connectionDetail}</Cap>
      <SettingsMachineResources resources={node.capabilities.machine_resources} history={history.data ?? []} historyFailed={history.isError} stale={!online} now={now} tr={tr} />
      <MachineProviderChecks key={probeNodeBoot(node) ?? "pending"} node={node} now={now} stale={stale} leaseTtlSeconds={leaseTtlSeconds} tr={tr} />
      {children}
      <DetailSection title={tr("작업량", "Workload")}>
        <DetailList>
          <DetailItem label={tr("실행 중", "Executing")}>{node.execution_active ?? unknown}</DetailItem>
          <DetailItem label={tr("예약 포함 / 최대", "Occupied / capacity")}>{node.execution_occupied ?? "—"} / {node.capabilities.execution_capacity?.slots ?? "—"}</DetailItem>
          <DetailItem label={tr("활성 세션", "Active sessions")}>{sessionCountsUnavailable ? unknown : node.active_session_count ?? unknown}</DetailItem>
          <DetailItem label={tr("전달 중인 작업", "Dispatches in transit")}>{node.active_dispatch_count ?? unknown}</DetailItem>
        </DetailList>
      </DetailSection>
      <DetailSection title={tr("머신 정보", "Device details")}>
        <DetailList>
          <DetailItem label={tr("장치 ID", "Device ID")}>{node.instance_id}</DetailItem>
          <DetailItem label={tr("환경", "Platform")}>{probe ? `${nodePlatformLabel(probe.os, tr)} / ${probe.arch}` : unknown} · {runtimeModeLabel(probe?.runtime_profile, tr)}</DetailItem>
          <DetailItem label={tr("API 주소", "API address")}>{machineApiOrigin(node.api_base_url) || tr("등록 안 됨", "Not advertised")}</DetailItem>
          {forwarding?.configured && nodeControlUnavailable(node, localId, stale) === "unreachable" && forwarding.reachability_status ? (
            <DetailItem label={tr("작업 전달 연결", "Forwarding")} tone="warn">{forwarding.reachability_status}</DetailItem>
          ) : null}
          <DetailItem label={tr("연결 신호", "Last heartbeat")}>
            {machineTimestamp(node.last_heartbeat_at, tr)}
            {timing ? <Cap className="block">{timing}</Cap> : null}
          </DetailItem>
          <DetailItem label={node.capabilities.running_build ? tr("시작 시각", "Process started") : tr("시작 또는 첫 등록", "Started or first registered")}>{machineTimestamp(node.started_at, tr)}</DetailItem>
          <DetailItem label={tr("프로세스 ID", "Process ID")}>{node.process_id ?? unknown}</DetailItem>
          <DetailItem label={tr("실행 방식", "Execution backends")}>{probe?.backends.join(", ") || unknown}</DetailItem>
          <DetailItem label={tr("라벨", "Device labels")}>{node.labels?.join(", ") || tr("없음", "None")}</DetailItem>
        </DetailList>
      </DetailSection>
    </>
  );
}
