import { useEffect, useMemo, useRef } from "react";
import { BreakdownChart, type BreakdownChartLabels, type BreakdownDimension, type BreakdownMeasure, type BreakdownRecord } from "../../kit/pro/breakdown-chart";
import type { TokenAnalyticsDailyPoint } from "../../types";
import type { TFunction } from "../dashboard/model";
import { formatCompactDate, formatCurrency, msg, type DailySeriesDescriptor } from "./statsModel";

export default function DailyTokenCompositionChart({
  t,
  daily,
  series,
  numbers,
}: {
  t: TFunction;
  daily: TokenAnalyticsDailyPoint[];
  series: DailySeriesDescriptor[];
  numbers: boolean;
}) {
  const records = useMemo<BreakdownRecord[]>(
    () =>
      daily.flatMap((day) =>
        series.map((item, index) => ({
          date: day.date,
          kind: item.key,
          tokens: day[item.key],
          cost: index === 0 ? day.cost : 0,
        })),
      ),
    [daily, series],
  );

  const dimensions = useMemo<BreakdownDimension[]>(
    () => [
      {
        id: "date",
        label: t(msg("날짜", "Date", "日付", "日期")),
        values: daily.map((day) => ({ id: day.date, label: formatCompactDate(day.date) })),
      },
      {
        id: "kind",
        label: t(msg("토큰 종류", "Token type", "トークン種別", "Token 类型")),
        values: series.map((item) => ({ id: item.key, label: item.label, color: item.color })),
      },
    ],
    [daily, series, t],
  );

  const measures = useMemo<BreakdownMeasure[]>(
    () => [
      { id: "tokens", label: t(msg("토큰", "Tokens", "トークン", "Token")), field: "tokens" },
      { id: "cost", label: t(msg("비용", "Cost", "コスト", "成本")), field: "cost", segmented: false, format: formatCurrency },
    ],
    [t],
  );

  const breakdownLabels = useMemo<Partial<BreakdownChartLabels>>(
    () => ({
      measurePicker: t(msg("보는 값", "Measure", "集計方法", "汇总方式")),
      closePicker: (label) => t(msg(`${label} 닫기`, `Close ${label}`, `${label}を閉じる`, `关闭${label}`)),
      clearSelection: t(msg("선택 해제", "Clear selection", "選択解除", "取消选择")),
      readoutHint: t(msg("막대를 누르면 그날 숫자가 나와요", "Tap a bar for that day's numbers", "棒をタップするとその日の数字が出ます", "点按柱形查看当天数字")),
      tableCaption: (chartTitle) => t(msg(
        `${chartTitle} 숫자. 합계에는 지금 보이는 종류만 들어가요. 흐린 열은 감춘 종류예요.`,
        `${chartTitle} breakdown values. Totals include visible segments only; dimmed columns show hidden segments.`,
        `${chartTitle}の詳細数値。合計は表示中の区分のみを含み、薄い列は非表示区分の元の数値です。`,
        `${chartTitle}详细数值。合计仅包含当前显示的分组，浅色列为隐藏分组的原始数值。`,
      )),
      hiddenInChart: t(msg(" (차트에서 감춤)", " (hidden in chart)", " (チャートで非表示)", "（图表中已隐藏）")),
      legendToggleLabel: (label) => t(msg(`${label} 켜고 끄기`, `Toggle ${label} visibility`, `${label}の表示切替`, `切换${label}显示`)),
      unsegmentedHint: t(msg("날짜별 전체 비용이에요.", "Total cost per day.", "日ごとの合計コストです。", "每日总成本。")),
      restoreAll: t(msg("모두 보기", "Restore all", "すべて復元", "全部恢复")),
    }),
    [t],
  );

  const wrapRef = useRef<HTMLDivElement>(null);
  const lastDate = daily.at(-1)?.date;
  useEffect(() => {
    const scroller = wrapRef.current?.querySelector(".aui-breakdown-chart-scroll");
    if (scroller) scroller.scrollLeft = scroller.scrollWidth;
  }, [daily.length, lastDate]);

  return (
    <div
      ref={wrapRef}
      data-testid="stats-daily-token-scroll"
      className={`min-w-0 overflow-x-auto [&_.aui-breakdown-chart]:max-w-none! [&_.aui-breakdown-chart-card]:rounded-none! [&_.aui-breakdown-chart-card]:border-0! [&_.aui-breakdown-chart-card]:bg-transparent! [&_.aui-breakdown-chart-card]:shadow-none! [&_.aui-breakdown-chart-chart]:mx-3! sm:[&_.aui-breakdown-chart-chart]:mx-4! [&_.aui-breakdown-chart-chart]:mt-3! [&_.aui-breakdown-chart-chart]:mb-2! [&_.aui-breakdown-chart-footer]:border-t! [&_.aui-breakdown-chart-footer]:border-[var(--line-soft)]! [&_.aui-breakdown-chart-heading]:hidden! [&_.aui-breakdown-chart-picker-button]:border-[var(--line-soft)]! [&_.aui-breakdown-chart-picker-button]:bg-transparent! min-[900px]:[&_.aui-breakdown-chart-picker-button]:h-7! min-[900px]:[&_.aui-breakdown-chart-picker-button]:px-2.5! min-[900px]:[&_.aui-breakdown-chart-picker-button]:text-xs! pointer-coarse:[&_.aui-breakdown-chart-picker-button]:h-11! max-[899px]:[&_.aui-breakdown-chart-picker-button]:text-[13px]! [&_.aui-breakdown-chart-pickers]:px-3! sm:[&_.aui-breakdown-chart-pickers]:px-4! [&_.aui-breakdown-chart-pickers]:pt-0! [&_.aui-breakdown-chart-pickers]:pb-1! [&_.aui-breakdown-chart-picker]:flex! [&_.aui-breakdown-chart-picker]:items-center! [&_.aui-breakdown-chart-picker:nth-child(n+2)]:hidden! [&_.aui-breakdown-chart-picker-button]:w-28! [&_.aui-breakdown-chart-pickers]:grid-cols-1! [&_.aui-breakdown-chart-table-shell_i]:hidden! [&_.aui-breakdown-chart-table-shell]:max-h-[19.5rem] [&_.aui-breakdown-chart-table-shell]:overflow-y-auto! [&_.aui-breakdown-chart-table-shell_th]:bg-[var(--bg-2)]! [&_.aui-breakdown-chart-tray]:bg-transparent! [&_.aui-breakdown-chart-tray]:p-0! ${numbers ? "" : "[&_.aui-breakdown-chart-table-shell]:hidden!"}`}
    >
      <BreakdownChart
        title={t(msg("일별 토큰과 비용", "Daily token & cost breakdown", "日次トークン・コスト内訳", "每日 Token 与成本分布"))}
        records={records}
        dimensions={dimensions}
        measures={measures}
        defaultMeasure="tokens"
        defaultSlice="date"
        defaultSegment="kind"
        labels={breakdownLabels}
      />
    </div>
  );
}
