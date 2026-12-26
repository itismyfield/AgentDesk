import { z } from "zod";
import { useEffect, useState, type CSSProperties } from "react";
import { RefreshCw } from "lucide-react";
import { ApiRequestError, request } from "../../api/httpClient";
import { Button } from "../../kit/free/button-clean";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import { Cap, CardNote, CardSkeleton, MeterBar, Num, SectionCard, StatusDot } from "../common/KitPrimitives";
import { formatClock } from "../dashboard/routineModel";
import type { TFunction } from "../dashboard/model";
import { autoPauseRule, pauseMeterScale } from "../home/homeModel";
import { NO_TOPICS, loadRuntimeConfig, useLiveRead } from "../home/useHomeData";
import { msg } from "./statsModel";

const usageWindow = z.object({ pct: z.number().nullish(), resetsAt: z.string().nullish() });
export type ClaudeWindow = z.infer<typeof usageWindow>;
const BASE_WINDOWS = ["fiveHour", "sevenDay"] as const;
const MODEL_WINDOWS = ["7d Fable", "7d Opus", "7d Sonnet"] as const;
const account = z.object({
  number: z.number().nullish(), label: z.string(), active: z.boolean().optional(), usageStatus: z.string().nullish(),
  usage: z.record(z.string(), usageWindow.nullable()).nullish(),
});
const accountsResponse = z.object({
  fetchedAt: z.string().optional(), usageDataStale: z.boolean().optional(),
  staleReason: z.string().nullish(), activeAccountNumber: z.number().nullish(), accounts: z.array(account).optional(),
});
export type ClaudeAccount = z.infer<typeof account>;
export type ClaudeAccountsResponse = z.infer<typeof accountsResponse>;
interface Load { status: "loading" | "ready" | "notInstalled" | "failed"; data: ClaudeAccountsResponse | null; error: string | null; hint: string | null }

const TIMEOUT_MS = 15_000, SWITCH_TIMEOUT_MS = 30_000, STALE_MS = 2 * 60_000;
const ICON_BTN_STYLE = { "--aui-button-clean-h": "44px" } as CSSProperties;

export function claudeWindowLabel(rawKey: string, t: TFunction): string {
  const n = rawKey.trim().toLowerCase().replace(/[\s_-]+/g, "");
  if (n === "fivehour" || n === "5h" || n === "5시간") return t(msg("5시간", "5 hours", "5時間", "5小时"));
  if (n === "sevenday" || n === "7d" || n === "7일") return t(msg("7일", "7 days", "7日", "7天"));
  if (n.includes("fable")) return t(msg("7일 상위 모델 (Fable)", "7d frontier model (Fable)", "7日 上位モデル (Fable)", "7天 高阶模型 (Fable)"));
  if (n.includes("opus")) return t(msg("7일 Opus 모델", "7d Opus model", "7日 Opus モデル", "7天 Opus 模型"));
  if (n.includes("sonnet")) return t(msg("7일 Sonnet 모델", "7d Sonnet model", "7日 Sonnet モデル", "7天 Sonnet 模型"));
  return rawKey;
}

export function unmeasuredWindowReason(account: ClaudeAccount, t: TFunction): string {
  const st = (account.usageStatus ?? "").toLowerCase();
  if (st === "token_expired" || st === "auth_expired" || st === "relogin_required") return t(msg("인증 만료 · 재로그인 필요", "Sign-in expired · re-authenticate"));
  if (st.includes("err") || st.includes("fail") || st.includes("unavail") || st.includes("rate")) return t(msg("사용량 조회 실패 · 새로고침으로 재확인", "Usage check failed · refresh to retry"));
  if (!account.active && !account.usage) return t(msg("쓰지 않는 계정 · 전환하거나 새로고침하면 측정돼요", "Inactive slot · measured on switch or refresh"));
  return t(msg("최근 호출 없음 · 첫 요청 후 집계돼요", "No recent window activity · measured after first call"));
}

function span(minutes: number, t: TFunction): string {
  const days = Math.floor(minutes / 1440), hours = Math.floor((minutes % 1440) / 60);
  if (days > 0) return t(msg(`${days}일 ${hours}시간`, `${days}d ${hours}h`, `${days}日 ${hours}時間`, `${days}天 ${hours}小时`));
  if (hours > 0) return t(msg(`${hours}시간 ${minutes % 60}분`, `${hours}h ${minutes % 60}m`, `${hours}時間 ${minutes % 60}分`, `${hours}小时 ${minutes % 60}分`));
  return t(msg(`${minutes}분`, `${minutes}m`, `${minutes}分`, `${minutes}分`));
}

export interface AccountWindowRow { key: string; label: string; pct: number | null; note: string | null }
export interface AccountRow { account: ClaudeAccount; name: string; windows: AccountWindowRow[]; reason: string | null }

export function accountLimits(data: ClaudeAccountsResponse | null, t: TFunction, now: number): AccountRow[] {
  const spareScore = (a: ClaudeAccount) => Math.max(a.usage?.fiveHour?.pct ?? Infinity, a.usage?.sevenDay?.pct ?? Infinity);
  return [...(data?.accounts ?? [])]
    .sort((a, b) => Number(Boolean(b.active)) - Number(Boolean(a.active)) || (spareScore(a) === spareScore(b) ? 0 : spareScore(a) - spareScore(b)))
    .map((account) => {
      const windows = [...BASE_WINDOWS, ...MODEL_WINDOWS.filter((key) => account.usage?.[key] != null)].map((key): AccountWindowRow => {
        const window = account.usage?.[key];
        const pct = typeof window?.pct === "number" && Number.isFinite(window.pct) ? Math.round(window.pct) : null;
        const left = window?.resetsAt ? new Date(window.resetsAt).getTime() - now : Number.NaN;
        const note = !Number.isFinite(left)
          ? (pct === null ? unmeasuredWindowReason(account, t) : null)
          : left < 60_000
            ? t(msg("곧 초기화", "Resets soon", "まもなくリセット", "即将重置"))
            : t(msg(`${span(Math.floor(left / 60_000), t)} 후 초기화`, `Resets in ${span(Math.floor(left / 60_000), t)}`));
        return { key, label: claudeWindowLabel(key, t), pct, note };
      });
      const measured = windows.some((window) => window.pct !== null);
      return {
        account,
        name: account.number == null ? t(msg("Claude 계정", "Claude account")) : t(msg(`${account.number}번`, `#${account.number}`)),
        windows: measured ? windows : [],
        reason: measured ? null : unmeasuredWindowReason(account, t),
      };
    });
}

function limitState(pct: number, warnAt: number, dangerAt: number, pausePct: number | null, t: TFunction): { tone: "accent" | "warn" | "err"; text: string | null } {
  if (pct >= 100) return { tone: "err", text: t(msg("한도 도달", "Limit reached")) };
  if (pct >= dangerAt * 100) return { tone: "err", text: pausePct === null ? t(msg("한도에 가까움", "Close to the limit")) : t(msg(`멈춤 기준 ${pausePct}% 이상`, `At or past the ${pausePct}% pause line`)) };
  if (pct >= warnAt * 100) return { tone: "warn", text: t(msg("한도에 가까움", "Close to the limit")) };
  return { tone: "accent", text: null };
}

function WhyUnread({ t, text }: { t: TFunction; text: string | null }) {
  if (!text) return null;
  return (
    <details className="min-w-0 text-xs leading-5 text-[var(--fg-muted)] [overflow-wrap:anywhere]">
      <summary className="w-fit cursor-pointer py-1 text-[var(--accent-fg)] pointer-coarse:py-3">{t(msg("못 읽은 이유 보기", "Why it could not be read"))}</summary>
      {text}
    </details>
  );
}

export function useClaudeAccounts(t: TFunction, view: "stats" | "settings", enabled = true) {
  const [load, setLoad] = useState<Load>({ status: "loading", data: null, error: null, hint: null });
  const [busy, setBusy] = useState(true);
  const [nonce, setNonce] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    let controller: AbortController | null = null;
    const read = async () => {
      controller?.abort();
      const current = new AbortController();
      controller = current;
      setBusy(true);
      try {
        const data = await request("/api/claude-accounts", { signal: current.signal, timeoutMs: TIMEOUT_MS, maxRetries: 0, suppressErrorToast: true }, accountsResponse);
        if (!current.signal.aborted) setLoad({ status: "ready", data, error: null, hint: null });
      } catch (error) {
        if (current.signal.aborted) return;
        const body = (error instanceof ApiRequestError && typeof error.body === "object" && error.body ? error.body : {}) as { status?: string; error?: string; install?: { command?: string } };
        const reason = body.error ?? (error instanceof ApiRequestError ? `HTTP ${error.status}` : String(error));
        setLoad((prev) => ({ ...prev, status: body.status === "not_installed" ? "notInstalled" : "failed", error: reason, hint: body.install?.command ?? null }));
      } finally { if (!current.signal.aborted) setBusy(false); }
    };
    void read();
    const stop = view === "stats" ? pollWhileVisible(() => void read(), 30_000) : undefined;
    return () => { controller?.abort(); stop?.(); };
  }, [nonce, view, enabled]);

  const { data } = load;
  const now = Date.now();
  const rows = accountLimits(data, t, now);
  const fetchedAt = data?.fetchedAt ? new Date(data.fetchedAt).getTime() : Number.NaN;
  const stale = Boolean(data?.usageDataStale) || (Number.isFinite(fetchedAt) && now - fetchedAt > STALE_MS);

  return { ...load, t, view, rows, fetchedAt, stale, busy, refresh: () => setNonce((v) => v + 1) };
}

export function StatsAccountLimits({ t, allowSwitch = false, className }: { t: TFunction; allowSwitch?: boolean; className?: string }) {
  const source = useClaudeAccounts(t, "stats");
  const { status, error, hint, rows, fetchedAt, busy, refresh } = source;
  return (
    <SectionCard title={t(msg("Claude 계정 한도", "Claude account limits", "Claude アカウントの上限", "Claude 账号上限"))} testId="stats-claude-accounts" className={className} aside={
      <span className="ml-auto flex min-w-0 items-center gap-1">
        {Number.isFinite(fetchedAt) ? <Cap className="font-display tabular-nums">{formatClock(fetchedAt)}</Cap> : null}
        <span className="-my-3 -mr-1.5 inline-flex">
          <Button variant="ghost" icon={<RefreshCw className={busy ? "animate-spin motion-reduce:animate-none" : undefined} />} aria-label={t(msg("Claude 계정 사용량 새로고침", "Refresh Claude accounts", "Claude アカウント使用量を更新", "刷新 Claude 账号用量"))} disabled={busy} style={ICON_BTN_STYLE} onClick={refresh} />
        </span>
      </span>
    }>
      {status === "notInstalled" ? (
        <CardNote>{t(msg("계정을 바꾸는 도구(cswap)가 설치되지 않았어요", "cswap is not installed", "cswap がインストールされていません", "尚未安装 cswap"))}<WhyUnread t={t} text={[hint, error].filter(Boolean).join(" · ")} /></CardNote>
      ) : status === "failed" && rows.length === 0 ? (
        <CardNote>{t(msg("Claude 계정 정보를 불러오지 못했어요", "Unable to load Claude accounts", "Claude アカウント情報を読み込めませんでした", "无法加载 Claude 账号信息"))}<WhyUnread t={t} text={error} /></CardNote>
      ) : status === "loading" && rows.length === 0 ? (
        <CardSkeleton label={t(msg("Claude 계정 사용량 불러오는 중", "Loading Claude account usage", "Claude アカウント使用量を読み込み中", "正在加载 Claude 账号用量"))} />
      ) : rows.length === 0 ? (
        <CardNote>{t(msg("등록된 Claude 계정이 없어요", "No Claude accounts registered", "登録された Claude アカウントがありません", "没有已注册的 Claude 账号"))}</CardNote>
      ) : (
        <ClaudeAccountList source={source} allowSwitch={allowSwitch} />
      )}
    </SectionCard>
  );
}

export function ClaudeAccountList({ source, allowSwitch, onSwitched }: {
  source: ReturnType<typeof useClaudeAccounts>; allowSwitch: boolean; onSwitched?: () => void;
}) {
  const { t, view, rows, data, stale, status, error, refresh } = source;
  const limits = view === "stats";
  const [confirmAccount, setConfirmAccount] = useState<ClaudeAccount | null>(null);
  const [switching, setSwitching] = useState(false);
  const [switchFeedback, setSwitchFeedback] = useState<{ tone: "ok" | "err"; message: string } | null>(null);
  const pauseRule = autoPauseRule(useLiveRead(loadRuntimeConfig, NO_TOPICS, limits).data);
  const { warnAt, dangerAt } = pauseMeterScale(pauseRule);
  const pausePct = pauseRule?.enabled && pauseRule.pct !== null && pauseRule.pct < 100 ? Math.round(dangerAt * 100) : null;

  const runSwitch = async (target: ClaudeAccount) => {
    if (target.number == null || switching) return;
    setSwitching(true); setSwitchFeedback(null);
    try {
      await request("/api/claude-accounts/switch", { method: "POST", body: JSON.stringify({ account: String(target.number) }), timeoutMs: SWITCH_TIMEOUT_MS, maxRetries: 0, suppressErrorToast: true }, z.object({ status: z.literal("ok"), switched: z.boolean() }));
      setConfirmAccount(null);
      setSwitchFeedback({ tone: "ok", message: t(msg(`${target.number}번 계정으로 전환했어요.`, `Switched to account #${target.number}.`)) });
      refresh();
      onSwitched?.();
    } catch (err) {
      const body = (err instanceof ApiRequestError && typeof err.body === "object" && err.body ? err.body : {}) as { error?: string };
      setSwitchFeedback({ tone: "err", message: t(msg(`계정 전환 실패: ${body.error ?? (err instanceof Error ? err.message : String(err))}`, `Could not change account: ${body.error ?? String(err)}`)) });
    } finally { setSwitching(false); }
  };

  return (
    <div className="border-t border-[var(--line-soft)]">
      {stale || status === "failed" ? (
        <div className="border-b border-[var(--line-soft)] px-3 py-2.5 text-xs leading-4 text-[var(--warn)] sm:px-4">
          {t(msg("최신이 아닌 사용량이에요", "Showing stale usage data", "古い使用量データを表示中", "正在显示过期用量数据"))}<WhyUnread t={t} text={data?.staleReason ?? error} />
        </div>
      ) : null}
      <ul aria-label={!limits ? "cswap" : t(msg("계정별 한도", "Limits by account", "アカウント別の上限", "按账号划分的上限"))} className="m-0 list-none divide-y divide-[var(--line-soft)] p-0">
        {rows.map(({ account, name, windows, reason }) => {
          const switchable = allowSwitch && !account.active && typeof account.number === "number";
          const confirming = switchable && confirmAccount?.number === account.number;
          return (
            <li key={account.number ?? name} className="flex min-w-0 flex-col gap-1.5 px-3 py-2 sm:px-4">
              <div className="flex min-h-7 min-w-0 items-center gap-2">
                <span className="shrink-0 text-[13px] leading-5 font-medium text-[var(--fg)]">{account.active ? `${name} · ${t(msg("사용 중", "In use", "使用中", "使用中"))}` : name}</span>
                {limits && reason ? <Cap className="min-w-0 flex-1 [word-break:keep-all]">{reason}</Cap> : <span className="flex-1" />}
                {switchable && !confirming ? (
                  <Button size="sm" variant="ghost" className="min-h-11! shrink-0 min-[900px]:min-h-7!" disabled={switching} data-testid={`stats-claude-switch-${account.number}`} aria-label={t(msg(`${name} 계정으로 전환`, `Use account ${name}`))} onClick={() => { setSwitchFeedback(null); setConfirmAccount(account); }}>
                    {t(msg("전환", "Use", "切り替え", "切换"))}
                  </Button>
                ) : null}
              </div>
              {limits && windows.map((window) => {
                const state = window.pct === null ? null : limitState(window.pct, warnAt, dangerAt, pausePct, t);
                const color = state && state.tone !== "accent" ? `var(--${state.tone})` : undefined;
                return (
                  <div key={window.key} className="flex min-w-0 flex-col gap-1 pb-1">
                    <div className="flex min-w-0 items-center gap-3 text-xs leading-4">
                      <span className="w-[38%] min-w-0 truncate text-[var(--fg-dim)]" title={window.label}>{window.label}</span>
                      <MeterBar ratio={(window.pct ?? 0) / 100} tone={state?.tone ?? "muted"} className="min-w-0 flex-1" />
                      <Num className="w-10 shrink-0 text-right" style={{ color }}>{window.pct === null ? "—" : `${window.pct}%`}</Num>
                    </div>
                    {state?.text || window.note ? (
                      <span className="text-[11px] leading-4 text-[var(--fg-muted)]">
                        {state?.text ? <span style={{ color }}>{state.text}</span> : null}{state?.text && window.note ? " · " : ""}{window.note}
                      </span>
                    ) : null}
                  </div>
                );
              })}
              {confirming ? (
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1 pb-1" data-testid="stats-claude-switch-confirm">
                  <span className="min-w-0 flex-1 text-[13px] leading-5 text-[var(--fg)] [word-break:keep-all]">{t(msg(`${name} 계정으로 바로 전환할까요?`, `Switch to account ${name} now?`))}</span>
                  <span className="flex shrink-0 items-center gap-1.5">
                    <Button size="sm" variant="ghost" className="min-h-11! min-[900px]:min-h-7!" disabled={switching} data-testid="stats-claude-switch-cancel" onClick={() => setConfirmAccount(null)}>{t(msg("취소", "Cancel"))}</Button>
                    <Button size="sm" variant="primary" className="min-h-11! min-[900px]:min-h-7!" loading={switching} disabled={switching} data-testid="stats-claude-switch-submit" onClick={() => void runSwitch(account)}>{t(msg("전환", "Confirm"))}</Button>
                  </span>
                </div>
              ) : null}
            </li>
          );
        })}
      </ul>
      {switchFeedback ? (
        <p role={switchFeedback.tone === "err" ? "alert" : "status"} data-testid="stats-claude-switch-feedback" className="m-0 flex items-center gap-1.5 border-t border-[var(--line-soft)] px-3 py-2.5 text-xs leading-4 [word-break:keep-all] sm:px-4">
          <StatusDot tone={switchFeedback.tone} />{switchFeedback.message}
        </p>
      ) : null}
      {pausePct !== null ? <p className="m-0 border-t border-[var(--line-soft)] px-3 py-2.5 text-xs leading-4 text-[var(--fg-muted)] sm:px-4">{t(msg("자동 진행은 AI 서비스 사용량을 보고 멈춰요", "Auto-run pauses are judged by provider usage"))}</p> : null}
    </div>
  );
}
