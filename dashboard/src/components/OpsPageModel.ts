import type { HealthResponse } from "../api";

export { describeDegradedReason } from "../lib/healthReasons";

export type SignalSeverity = "normal" | "warning" | "danger";

interface Threshold {
  warning: number;
  danger: number;
}

export interface SignalCard {
  key: "deferred_hooks" | "pending_queue" | "connected_providers" | "recovery_seconds";
  label: string;
  value: string;
  rawValue?: number;
  note?: string;
}

export interface BottleneckRow {
  kind: string;
  label: string;
  count: number;
  severity: Exclude<SignalSeverity, "normal">;
  detail: string;
}

export const STALE_AFTER_MS = 75_000;
export const LIVE_POLL_INTERVAL_MS = 5_000;

type MetricKey = Exclude<SignalCard["key"], "connected_providers">;

const SIGNAL_THRESHOLDS: Record<MetricKey, Threshold> = {
  deferred_hooks: { warning: 1, danger: 3 },
  pending_queue: { warning: 1, danger: 3 },
  recovery_seconds: { warning: 180, danger: 600 },
};

export function resolveSeverity(value: number, threshold: Threshold): SignalSeverity {
  if (value >= threshold.danger) return "danger";
  if (value >= threshold.warning) return "warning";
  return "normal";
}

export function formatNumber(value: number): string {
  return new Intl.NumberFormat("en-US").format(value);
}

export function formatBytes(value: number): string {
  const safe = Math.max(0, value);
  if (safe >= 1024 * 1024 * 1024) return `${(safe / (1024 * 1024 * 1024)).toFixed(1)} GiB`;
  if (safe >= 1024 * 1024) return `${(safe / (1024 * 1024)).toFixed(1)} MiB`;
  if (safe >= 1024) return `${(safe / 1024).toFixed(1)} KiB`;
  return `${formatNumber(safe)} B`;
}

export function formatDurationCompact(seconds: number, isKo = false): string {
  const safe = Math.max(0, Math.round(seconds));
  if (safe >= 86_400) {
    const days = Math.floor(safe / 86_400);
    const hours = Math.floor((safe % 86_400) / 3600);
    return isKo ? `${days}일 ${hours}시간` : `${days}d ${hours}h`;
  }
  if (safe >= 3600) {
    const hours = Math.floor(safe / 3600);
    const minutes = Math.floor((safe % 3600) / 60);
    return isKo ? `${hours}시간 ${minutes}분` : `${hours}h ${minutes}m`;
  }
  if (safe >= 60) {
    const minutes = Math.floor(safe / 60);
    const remainSeconds = safe % 60;
    return isKo ? `${minutes}분 ${remainSeconds}초` : `${minutes}m ${remainSeconds}s`;
  }
  return isKo ? `${safe}초` : `${safe}s`;
}

export function publicOnlyHealthNote(health: HealthResponse | null | undefined, tr: (ko: string, en: string) => string): string | null {
  if (health?.publicOnly === "forbidden") return tr("자세한 지표는 서버가 도는 맥에서 열 때만 보여요.", "Detailed metrics show only on the Mac running the server.");
  if (health?.publicOnly === "failed") return tr("자세한 상태를 읽지 못해 요약만 보여요.", "Detailed health did not load; showing the summary.");
  return null;
}

export function buildSignalCards(data: HealthResponse, isKo: boolean): SignalCard[] {
  if (data.publicOnly) return [];
  const deferredHooks = data.deferred_hooks ?? 0;
  const pendingQueue = data.queue_depth ?? 0;
  const recoverySeconds = data.recovery_duration ?? 0;
  const providers = data.providers ?? [];
  const providerCount = providers.length;
  const connectedProviderCount = providers.filter((p) => p.connected).length;

  return [
    {
      key: "deferred_hooks",
      label: isKo ? "후처리 대기" : "Deferred hooks",
      value: formatNumber(deferredHooks),
    },
    {
      key: "pending_queue",
      label: isKo ? "처리 대기" : "Pending queue",
      value: formatNumber(pendingQueue),
      note: isKo
        ? `진행 중 ${formatNumber(data.global_active ?? 0)} · 마무리 중 ${formatNumber(data.global_finalizing ?? 0)}`
        : `active ${formatNumber(data.global_active ?? 0)} · finalizing ${formatNumber(data.global_finalizing ?? 0)}`,
    },
    {
      key: "connected_providers",
      label: isKo ? "연결된 AI 서비스" : "Connected providers",
      value: formatNumber(connectedProviderCount),
      rawValue: connectedProviderCount,
      note:
        providerCount === 0
          ? isKo
            ? "등록된 AI 서비스 없음"
            : "no providers configured"
          : connectedProviderCount === providerCount
            ? isKo
              ? `AI 서비스 ${formatNumber(connectedProviderCount)}개 연결`
              : `${formatNumber(connectedProviderCount)} providers connected`
            : isKo
              ? `AI 서비스 ${formatNumber(connectedProviderCount)}/${formatNumber(providerCount)}개 연결`
              : `${formatNumber(connectedProviderCount)}/${formatNumber(providerCount)} providers connected`,
    },
    {
      key: "recovery_seconds",
      label: isKo ? "복구 시간" : "Recovery",
      value: formatDurationCompact(recoverySeconds, isKo),
    },
  ];
}

export function buildBottlenecks(data: HealthResponse, isKo: boolean): BottleneckRow[] {
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  const rows: BottleneckRow[] = [];
  const disconnectedProviders = (data.providers ?? []).filter((provider) => !provider.connected).length;
  const restartPendingProviders = (data.providers ?? []).filter((provider) => provider.restart_pending).length;
  const providerQueueDepth = (data.providers ?? []).reduce(
    (sum, provider) => sum + Math.max(provider.queue_depth ?? 0, 0),
    0,
  );

  const addMetricBottleneck = (
    key: MetricKey,
    count: number,
    label: string,
    detail: string,
  ) => {
    const severity = resolveSeverity(count, SIGNAL_THRESHOLDS[key]);
    if (severity === "normal" || count <= 0) return;
    rows.push({ kind: key, label, count, severity, detail });
  };

  addMetricBottleneck("deferred_hooks", data.deferred_hooks ?? 0, tr("후처리 대기", "Deferred hooks"), tr("응답이 끝난 뒤 처리할 일이 쌓였어요.", "Post-turn work is backing up."));
  addMetricBottleneck("pending_queue", data.queue_depth ?? 0, tr("처리 대기", "Pending queue"), tr("아직 시작하지 못한 요청이에요.", "Requests not started yet."));
  addMetricBottleneck("recovery_seconds", data.recovery_duration ?? 0, tr("복구 시간", "Recovery"), tr("재시작 뒤 이전 작업을 되살리는 데 오래 걸렸어요.", "Restoring work after restart took long."));

  if (disconnectedProviders > 0) {
    rows.push({
      kind: "provider_disconnects",
      label: tr("AI 서비스 연결 끊김", "Provider disconnects"),
      count: disconnectedProviders,
      severity: disconnectedProviders >= 2 ? "danger" : "warning",
      detail: tr("연결이 끊긴 AI 서비스 수예요.", "Providers that are disconnected."),
    });
  }

  if (restartPendingProviders > 0) {
    rows.push({
      kind: "restart_pending",
      label: tr("재시작 대기", "Restart pending"),
      count: restartPendingProviders,
      severity: restartPendingProviders >= 2 ? "danger" : "warning",
      detail: tr("재시작을 기다리는 AI 서비스 수예요.", "Providers waiting for a restart."),
    });
  }

  if (providerQueueDepth > 0) {
    rows.push({
      kind: "provider_queue",
      label: tr("AI 서비스 대기열", "Provider queue"),
      count: providerQueueDepth,
      severity: resolveSeverity(providerQueueDepth, SIGNAL_THRESHOLDS.pending_queue) === "danger" ? "danger" : "warning",
      detail: tr("AI 서비스마다 기다리는 건수를 더한 값이에요.", "Sum of per-provider queue depth."),
    });
  }

  return rows;
}

export function translateStatus(status: string, isKo: boolean): string {
  if (status === "healthy") return isKo ? "정상" : "Healthy";
  if (status === "degraded") return isKo ? "주의" : "Degraded";
  if (status === "unhealthy") return isKo ? "장애" : "Unhealthy";
  return status.toUpperCase();
}
