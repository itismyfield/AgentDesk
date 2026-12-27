import type { ReactNode } from "react";
import type { DispatchedSession } from "../../types";
import { getProviderMeta } from "../../app/providerTheme";
import { formatRelativeTime } from "../../app/shellFormatting";
import { ContextCompaction } from "../../kit/pro/context-compaction";
import { computePromptCacheStatus, formatPromptCacheLabel } from "../../lib/agentObservability";
import { useNow } from "../../lib/useNow";
import type { Translator } from "../agent-manager/types";
import { normalizeTimestamp, sessionStateText } from "./SessionPanelModel";

export function inferSessionContextLimit(model: string | null | undefined): number {
  const normalized = (model ?? "").toLowerCase();
  if (/\[1m\]|-1m\b|\b1m\b|1000k|gemini/.test(normalized)) return 1_000_000;
  if (/256k/.test(normalized)) return 256_000;
  if (/128k|gpt-4o\b/.test(normalized)) return 128_000;
  return 200_000;
}

export function SessionInfoCard({ id, session: s, tr, isKo }: {
  id: string; session: DispatchedSession; locale?: string; tr: Translator; isKo: boolean;
}) {
  const nowMs = useNow(s.provider === "claude" ? 5_000 : 60_000);
  const lastSeen = normalizeTimestamp(s.last_seen_at), connected = normalizeTimestamp(s.connected_at);
  const at = (time: number) => new Date(time).toLocaleString(isKo ? "ko-KR" : "en-US");
  const providerLabel = getProviderMeta(s.provider).label;
  const cacheStatus = computePromptCacheStatus({
    provider: s.provider,
    lastActivityMs: lastSeen ?? connected,
    isWorking: s.status === "working" || s.status === "turn_active",
    nowMs,
  });
  const rows = ([
    [tr("상태", "State"), `${sessionStateText(s, tr)} (${s.status})`],
    ["Provider", providerLabel],
    [tr("모델", "Model"), s.model],
    [tr("프롬프트 캐시", "Prompt cache"), cacheStatus ? formatPromptCacheLabel(cacheStatus, tr) : null],
    [tr("세션 요약", "Summary"), s.session_info, "whitespace-pre-line"],
    [tr("마지막 신호", "Last signal"), lastSeen && `${formatRelativeTime(lastSeen, isKo)} · ${at(lastSeen)}`],
    [tr("접속", "Connected"), connected && at(connected)],
    [tr("세션 ID", "Session ID"), s.id, "font-mono"],
    [tr("세션 키", "Session key"), s.session_key, "font-mono text-xs break-all"],
  ] satisfies Array<[string, ReactNode, string?]>).filter(([, value]) => value);
  const hasTokenMetrics = typeof s.tokens === "number" && Number.isFinite(s.tokens) && s.tokens > 0;

  return (
    <div id={id} className="flex min-w-0 flex-col gap-3 border-t border-(--line-soft) px-3 py-3 text-[13px] leading-5 sm:px-4">
      <dl className="m-0 grid min-w-0 grid-cols-[5.5rem_minmax(0,1fr)] gap-x-3 gap-y-1.5">
        {rows.map(([label, value, valueClass]) => (
          <div key={label} className="contents">
            <dt className="text-(--fg-muted)">{label}</dt>
            <dd className={`m-0 min-w-0 text-(--fg) [overflow-wrap:anywhere] ${valueClass ?? ""}`}>{value}</dd>
          </div>
        ))}
      </dl>
      {hasTokenMetrics ? (
        <div data-testid={`session-context-${s.id}`} className="min-w-0">
          <ContextCompaction
            title={tr("맥락 사용량", "Context usage")}
            model={s.model || providerLabel}
            limit={inferSessionContextLimit(s.model)}
            threshold={0.8}
            labels={{
              usedOfLimit: (used, lim) => <><b>{used}</b> {tr(`/ ${lim}`, `of ${lim}`)}</>,
              leftCompactsAt: (left, at) => tr(`남음 ${left} · 압축 기준 ${at}`, `${left} left · compacts at ${at}`),
              empty: tr("압축할 항목이 없어요.", "Nothing to compact."),
              compactingPrefix: tr("압축 중 ", "Compacting "),
            }}
            items={[
              {
                id: `session-${s.id}-active`,
                kind: "assistant",
                label: tr("활성 세션 토큰", "Active session tokens"),
                tokens: s.tokens,
              },
            ]}
          />
        </div>
      ) : null}
    </div>
  );
}
