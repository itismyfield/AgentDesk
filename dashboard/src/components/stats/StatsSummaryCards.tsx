import type { TokenAnalyticsResponse } from "../../types";
import { cn, KitCard } from "../common/KitPrimitives";
import type { TFunction } from "../dashboard/model";
import { formatCompactDate, formatCurrency, formatTokens, msg, type MetricDelta } from "./statsModel";

export function StatsSummaryGrid({
  t,
  numberFormatter,
  rangeDays,
  summary,
  loading,
  failed,
  tokenMomentumDelta,
  cacheSavingsDelta,
}: {
  t: TFunction;
  numberFormatter: Intl.NumberFormat;
  rangeDays: number;
  summary: TokenAnalyticsResponse["summary"] | null | undefined;
  loading: boolean;
  failed: boolean;
  tokenMomentumDelta: MetricDelta | null;
  cacheSavingsDelta: MetricDelta | null;
}) {
  const notice = t(loading
    ? msg("불러오는 중", "Loading", "読み込み中", "正在加载")
    : failed
      ? msg("확인할 수 없어요", "Unavailable", "確認できません", "无法确认")
      : msg("기록이 없어요", "Nothing recorded", "記録がありません", "没有记录"));
  const peak = summary?.peak_day ?? null;
  const average = summary?.average_daily_tokens ?? 0;
  const peakRatio = peak && average > 0 ? (peak.total_tokens / average).toFixed(1) : null;
  const days = numberFormatter.format(rangeDays);
  const active = numberFormatter.format(summary?.active_days ?? 0);
  const saved = formatCurrency(summary?.cache_discount ?? 0);
  const savedRate = cacheSavingsDelta ? ` (${cacheSavingsDelta.value.replace("-", "")})` : "";
  const facts = [
    {
      testId: "stats-summary-total-tokens",
      label: t(msg("토큰", "Tokens", "トークン", "Token")),
      value: summary ? formatTokens(summary.total_tokens) : null,
      note: tokenMomentumDelta
        ? t(msg(`앞 절반보다 ${tokenMomentumDelta.value}`, `${tokenMomentumDelta.value} vs first half`, `前半比 ${tokenMomentumDelta.value}`, `较前半 ${tokenMomentumDelta.value}`))
        : t(msg(`${days}일 합계`, `${days}-day total`, `${days}日合計`, `${days} 天合计`)),
    },
    {
      testId: "stats-summary-api-spend",
      label: t(msg("비용", "Cost", "コスト", "成本")),
      value: summary ? formatCurrency(summary.total_cost) : null,
      note: t(msg(`캐시로 ${saved}${savedRate} 절감`, `${saved}${savedRate} saved by cache`, `キャッシュで ${saved}${savedRate} 節約`, `缓存节省 ${saved}${savedRate}`)),
    },
    {
      testId: "stats-summary-daily-average",
      label: t(msg("하루 평균", "Daily average", "1日平均", "日均")),
      value: summary ? formatTokens(Math.round(average)) : null,
      note: t(msg(`${days}일 중 ${active}일 사용`, `Used on ${active} of ${days} days`, `${days}日中${active}日使用`, `${days} 天中使用 ${active} 天`)),
    },
    {
      testId: "stats-summary-peak-day",
      label: t(msg("가장 많이 쓴 날", "Busiest day", "最多使用日", "用量最高日")),
      value: summary ? (peak ? formatCompactDate(peak.date) : "—") : null,
      note: peak
        ? `${formatTokens(peak.total_tokens)}${peakRatio ? t(msg(` · 평균의 ${peakRatio}배`, ` · ${peakRatio}x average`, ` · 平均の${peakRatio}倍`, ` · 平均的 ${peakRatio} 倍`)) : ""}`
        : t(msg("기록이 없어요", "Nothing recorded", "記録がありません", "没有记录")),
    },
  ];

  return (
    <KitCard as="section" aria-label={t(msg(`최근 ${rangeDays}일 사용량`, `Usage, last ${rangeDays} days`, `直近${rangeDays}日の使用量`, `最近 ${rangeDays} 天用量`))} data-testid="stats-usage">
      <dl data-testid="stats-summary-grid" className="m-0 grid grid-cols-2 min-[900px]:grid-cols-4">
        {facts.map((fact, index) => (
          <div
            key={fact.testId}
            data-testid={fact.testId}
            className={cn(
              "flex min-w-0 flex-col gap-0.5 border-[var(--line-soft)] px-3 py-3 sm:px-4 min-[900px]:border-t-0",
              index % 2 === 1 && "border-l",
              index === 2 && "min-[900px]:border-l",
              index > 1 && "border-t",
            )}
          >
            <dt className="text-xs leading-4 text-[var(--fg-muted)]">{fact.label}</dt>
            <dd className="m-0 font-display text-xl leading-7 font-semibold text-[var(--fg)] tabular-nums">{fact.value ?? "—"}</dd>
            <dd className="m-0 truncate text-xs leading-4 text-[var(--fg-muted)] tabular-nums">{fact.value === null ? notice : fact.note}</dd>
          </div>
        ))}
      </dl>
    </KitCard>
  );
}
