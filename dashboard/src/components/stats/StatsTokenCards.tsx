import { Suspense, lazy, useState } from "react";
import { BarChart3 } from "lucide-react";
import { Button } from "../../kit/free/button-clean";
import { Skeleton } from "../../kit/free/skeleton-clean";
import type { TokenAnalyticsDailyPoint } from "../../types";
import type { TFunction } from "../dashboard/model";
import { SectionCard } from "../common/KitPrimitives";
import { msg, type DailySeriesDescriptor } from "./statsModel";
import { StatsEmpty } from "./StatsCardPrimitives";

const DailyTokenCompositionChart = lazy(() => import("./DailyTokenCompositionChart"));

function ChartPlaceholder() {
  return (
    <div aria-hidden="true">
      <Skeleton width="100%" height={208} radius={8} />
      <div className="mt-2 flex items-center gap-2">
        <Skeleton width={44} height={44} radius={8} />
        <Skeleton width="100%" height={12} line />
        <Skeleton width={44} height={44} radius={8} />
      </div>
    </div>
  );
}

export function DailyTokenCompositionCard({
  t,
  loading,
  failed,
  daily,
  series,
  className,
}: {
  t: TFunction;
  loading: boolean;
  failed: boolean;
  daily: TokenAnalyticsDailyPoint[];
  series: DailySeriesDescriptor[];
  className?: string;
}) {
  const firstUsed = daily.findIndex((day) => day.total_tokens > 0);
  const allZero = daily.length > 0 && firstUsed === -1;
  const shownDaily = firstUsed > 0 ? daily.slice(firstUsed) : daily;
  const [numbers, setNumbers] = useState(false);

  return (
    <SectionCard
      title={t(msg("일별 추이", "Daily usage", "日別推移", "每日趋势"))}
      testId="stats-daily-token-chart"
      className={className}
      aside={daily.length > 0 ? (
        <Button size="sm" variant="ghost" className="-my-3 min-h-11! min-[900px]:-my-1 min-[900px]:min-h-7!" aria-expanded={numbers} onClick={() => setNumbers(!numbers)}>
          {numbers ? t(msg("숫자 숨기기", "Hide numbers", "数字を隠す", "隐藏数字")) : t(msg("숫자로 보기", "Show numbers", "数字で見る", "查看数字"))}
        </Button>
      ) : undefined}
    >
      <div className="min-w-0">
        {daily.length === 0 ? (
          loading ? (
            <div role="status" className="px-3 pb-3 sm:px-4" aria-label={t(msg("일별 토큰을 불러오는 중이에요", "Loading daily token chart."))}>
              <ChartPlaceholder />
            </div>
          ) : (
            <StatsEmpty
              icon={<BarChart3 size={18} />}
              testId="stats-daily-empty"
              title={failed
                ? t(msg("일별 토큰을 불러오지 못했어요", "Daily tokens could not be loaded"))
                : t(msg("보여 줄 일별 토큰이 없어요", "No daily token data available."))}
              text={failed
                ? t(msg("위의 다시 시도를 누르면 이 기간을 다시 불러와요.", "Use Retry above to load this range again."))
                : t(msg("에이전트가 일하면 날짜별 토큰이 여기에 쌓여요.", "Tokens appear here by day once agents run."))}
            />
          )
        ) : (
          <>
            {allZero ? (
              <p className="m-0 px-3 pb-2 text-xs leading-5 text-[var(--fg-muted)] sm:px-4" data-testid="stats-daily-zero">
                {t(msg("이 기간에는 기록된 토큰이 0이에요.", "No tokens were recorded in this range."))}
              </p>
            ) : null}
            <Suspense fallback={<div className="px-3 pb-3 sm:px-4"><ChartPlaceholder /></div>}>
              <DailyTokenCompositionChart t={t} daily={shownDaily} series={series} numbers={numbers} />
            </Suspense>
          </>
        )}
      </div>
    </SectionCard>
  );
}
