import { useState } from "react";
import { PageFrame } from "../app/PageFrame";
import { RoutinesTimelineWidget } from "./dashboard/RoutinesTimelineWidget";
import { useSettings } from "../contexts/SettingsContext";
import { useI18n } from "../i18n";
import { SegmentedControl } from "../kit/free/segmented-control-clean";

export default function RoutinesPageView() {
  const [view, setView] = useState<"schedule" | "archive">("schedule");
  const { settings } = useSettings();
  const { language, locale, t } = useI18n(settings.language);

  return (
    <PageFrame
      testId="routines-page"
      title={t({ ko: "루틴", en: "Routines", ja: "ルーチン", zh: "例程" })}
      actions={
        <SegmentedControl
          aria-label={t({ ko: "루틴 보기", en: "Routine view", ja: "ルーチン表示", zh: "例程视图" })}
          variant="tray"
          value={view}
          onChange={setView}
          options={[
            { value: "schedule", label: t({ ko: "배치표", en: "Schedule", ja: "スケジュール", zh: "排程" }) },
            { value: "archive", label: t({ ko: "실행 아카이브", en: "Run archive", ja: "実行履歴", zh: "运行存档" }) },
          ]}
        />
      }
      description={view === "archive" ? t({
        ko: "한국 시간 기준으로 모든 루틴의 실행 결과와 오류를 날짜별로 확인해요.",
        en: "Browse results and errors for all routines by start date in Korea (KST).",
        ja: "すべてのルーチンの実行結果とエラーを韓国時間の開始日別に確認します。",
        zh: "按韩国时间的启动日期查看全部例程的运行结果和错误。",
      }) : t({
        ko: "주간·시간대별 예약 배치와 최근 실행 결과를 확인하고 필요할 때 바로 실행해요.",
        en: "Review weekly scheduled slots, latest outcomes, and trigger routines on demand.",
        ja: "週間スケジュールと直近の結果を確認し、必要に応じて即時実行します。",
        zh: "查看每周排程与最近运行结果，并可按需立即运行。",
      })}
    >
      <RoutinesTimelineWidget archive={view === "archive"} t={t} localeTag={locale} language={language} />
    </PageFrame>
  );
}
