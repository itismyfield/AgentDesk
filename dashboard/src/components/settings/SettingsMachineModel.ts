import type { ClusterNode, ClusterNodesResponse, ProviderObservation } from "../../api/clusterNodes";
import type { DotTone } from "../common/KitPrimitives";
import type { SettingsTr } from "./SettingsPanelTypes";

export const MACHINE_REFRESH_INTERVAL_MS = 5_000;
export const MACHINE_SNAPSHOT_MAX_AGE_MS = MACHINE_REFRESH_INTERVAL_MS * 3;
export const MACHINE_CLOCK_INTERVAL_MS = 5_000;
const MILLISECONDS_PER_SECOND = 1_000;

export function machineRole(role: string | null | undefined): "Hub" | "Runner" | null {
  if (role === "hub" || role === "leader") return "Hub";
  if (role === "runner" || role === "worker") return "Runner";
  return null;
}

export function machineOnline(node: ClusterNode, now: number, leaseTtlSeconds?: number | null): boolean {
  if (node.status !== "online") return false;
  const heartbeat = Date.parse(node.last_heartbeat_at ?? "");
  return !leaseTtlSeconds || !Number.isFinite(heartbeat)
    || now - heartbeat < leaseTtlSeconds * MILLISECONDS_PER_SECOND;
}

export function machinesNeedingAttention(data: ClusterNodesResponse | undefined, now: number): number {
  if (!data?.cluster.enabled) return 0;
  return data.nodes.filter((node) => !machineOnline(node, now, data.cluster.lease_ttl_secs)).length;
}

export type MachineConnection = { tone: DotTone; label: string; detail: string };

export function machineConnection(
  node: ClusterNode, localId: string | null | undefined, stale: boolean,
  now: number, leaseTtlSeconds: number | null | undefined, tr: SettingsTr,
): MachineConnection {
  if (stale) return {
    tone: "warn", label: tr("정보 갱신 필요", "Snapshot stale"),
    detail: tr("마지막으로 받은 정보예요. 지금 연결됐는지는 다시 확인해야 해요.", "This is the last snapshot. Current connectivity needs a fresh check."),
  };
  if (!machineOnline(node, now, leaseTtlSeconds)) {
    if (node.status === "offline" && node.capabilities.startup_failure === "schema_ahead") return {
      tone: "err", label: tr("옛 판이라 붙지 못함", "Outdated server version"),
      detail: tr("데이터베이스가 이 컴퓨터의 서버보다 먼저 업데이트됐어요. 서버를 최신 판으로 업데이트해 주세요.", "The database was upgraded beyond this server version. Update the server on this machine."),
    };
    const known = node.status === "online" || node.status === "offline";
    return {
      tone: known ? "err" : "neutral",
      label: known ? tr("오프라인", "Offline") : tr("상태 미확인", "Status unknown"),
      detail: tr("이 컴퓨터에서 오는 연결 신호가 없어요.", "No current online heartbeat has been confirmed."),
    };
  }
  if (node.instance_id === localId) return {
    tone: "ok", label: tr("현재 서버", "Current server"),
    detail: tr("이 대시보드를 띄운 컴퓨터예요.", "This machine serves the API used by this dashboard."),
  };
  const forwarding = node.forwarding_diagnostics;
  if (!forwarding?.configured) return {
    tone: "warn", label: tr("연결 설정 필요", "Connection setup needed"),
    detail: tr("신호는 오지만 이 서버에서 작업을 보낼 주소를 아직 정하지 않았어요.", "Heartbeats are arriving, but a trusted remote forwarding route is not configured."),
  };
  if (!forwarding.trust_validated || !forwarding.reachability_verified || (forwarding.expires_at_ms ?? 0) <= now) return {
    tone: "warn", label: tr("연결 확인 필요", "Connection unverified"),
    detail: tr("신호는 오지만 작업을 보내는 연결의 인증을 확인하지 못했어요.", "Remote authentication and target identity need verification separately from heartbeats."),
  };
  return {
    tone: "ok", label: tr("연결 확인됨", "Connection verified"),
    detail: tr("이 서버에서 그 컴퓨터까지 인증과 연결을 확인했어요.", "Authentication and target identity have been verified from the current server."),
  };
}

export function machineApiOrigin(value: string | null | undefined): string | null {
  if (!value) return null;
  try {
    const url = new URL(value);
    return ["http:", "https:"].includes(url.protocol) ? url.origin : null;
  } catch { return null; }
}

const READINESS_REASONS: Record<string, [string, string]> = {
  node_offline: ["컴퓨터가 꺼져 있어요", "Node offline"],
  node_stale: ["연결 신호가 늦어요", "Node heartbeat stale"],
  execution_evidence_missing: ["실행 검사를 기다려요", "Execution probe pending"],
  execution_evidence_stale: ["실행 검사가 오래됐어요", "Execution probe expired"],
  provider_not_probed: ["아직 검사하지 않았어요", "Provider not probed"],
  provider_cli_unavailable: ["CLI를 실행하지 못해요", "CLI unavailable"],
  provider_credentials_missing: ["이 컴퓨터에 로그인 정보가 없어요", "Local credentials missing"],
  intake_poller_stale: ["작업을 받는지 확인이 필요해요", "Intake progress stale"],
  trusted_forward_origin_missing: ["작업을 보낼 주소가 없어요", "Trusted forwarding origin missing"],
  forward_origin_unreachable: ["작업을 보낼 주소에 닿지 않아요", "Forwarding origin unreachable"],
};

export function machineReadinessReason(reason: string, tr: SettingsTr): string {
  const labels = READINESS_REASONS[reason];
  return labels ? tr(...labels) : reason;
}

export function newerObservation(a?: ProviderObservation | null, b?: ProviderObservation | null) {
  return a && (!b || a.observed_at_ms >= b.observed_at_ms) ? a : b;
}

type ProviderCheck = NonNullable<ProviderObservation["providers"][keyof ProviderObservation["providers"]]>;

export interface MachineProviderRow {
  id: string;
  tone: DotTone;
  cli: string;
  readiness: string;
  reasons: string[];
}

export function machineProviderRows({ node, observation, stale, now, leaseTtlSeconds, tr }: {
  node: ClusterNode;
  observation?: ProviderObservation | null;
  stale: boolean;
  now: number;
  leaseTtlSeconds?: number | null;
  tr: SettingsTr;
}): MachineProviderRow[] {
  const probe = node.capabilities.execution_readiness;
  const current = !stale && machineOnline(node, now, leaseTtlSeconds) && Boolean(probe && probe.expires_at_ms > now);
  const lead = (observation?.observed_at_ms ?? 0) - (probe?.observed_at_ms ?? 0);
  const ahead = lead > 0;
  const checks: Record<string, ProviderCheck | undefined> = observation?.providers ?? {};
  const reports = node.execution_readiness?.providers ?? {};

  return [...new Set([...Object.keys(probe?.providers ?? {}), ...Object.keys(checks), ...Object.keys(reports)])].flatMap((id) => {
    const evidence = probe?.providers?.[id];
    const check = checks[id];
    const report = reports[id];
    const newest = lead >= 0 ? check ?? evidence : evidence ?? check;
    const brokenCli = newest?.cli_installed !== false && (newest?.failure === "cli_timeout" || newest?.failure === "cli_unavailable");
    const installed = Boolean(evidence?.cli_installed ?? evidence?.cli_usable) || Boolean(check?.cli_installed) || Boolean(report?.eligible) || brokenCli;
    if (!installed) return [];

    const version = newest?.version ?? check?.version ?? evidence?.version;
    const cli = newest?.cli_usable
      ? version ? `CLI ${version}` : tr("CLI 사용 가능", "CLI available")
      : newest?.failure === "cli_missing" ? tr("CLI 미설치", "CLI not installed")
      : newest?.failure === "cli_timeout" ? tr("CLI 응답 시간 초과", "CLI timed out")
      : tr("CLI 실행 불가", "CLI unavailable");

    const missingCredentials = check?.credential_present === false ? ["provider_credentials_missing"] : [];
    const [tone, readiness, codes]: [DotTone, string, string[]] = ahead
      ? ["neutral", tr("새 검사 반영 대기", "Awaiting heartbeat"), missingCredentials]
      : !current ? ["warn", tr("검사 갱신 필요", "Probe refresh needed"), missingCredentials]
      : evidence && !evidence.cli_usable ? ["warn", tr("CLI 확인 필요", "CLI needs attention"), report?.reasons ?? []]
      : !report ? ["neutral", tr("실행 미설정", "Execution not configured"), missingCredentials]
      : !report.eligible ? ["warn", tr("실행 보류", "Not ready"), report.reasons]
      : ["ok", tr("신규 실행 가능", "Ready for new work"), report.reasons];
    return [{ id, tone, cli, readiness, reasons: codes.map((code) => machineReadinessReason(code, tr)) }];
  });
}
