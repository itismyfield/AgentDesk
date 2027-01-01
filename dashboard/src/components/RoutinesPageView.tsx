import { useSearchParams } from "react-router";
import { useState } from "react";
import { PageFrame } from "../app/PageFrame";
import { GlobalStopButton } from "./dashboard/GlobalStopButton";
import { RoutinesTimelineWidget } from "./dashboard/RoutinesTimelineWidget";
import { useSettings } from "../contexts/SettingsContext";
import { useI18n } from "../i18n";
import { SegmentedControl } from "../kit/free/segmented-control-clean";

export default function RoutinesPageView({ autoOpenCreate = false, onAutoOpenConsumed }: { autoOpenCreate?: boolean; onAutoOpenConsumed?: () => void } = {}) {
  const [params, setParams] = useSearchParams();
  const linkedId = params.get("id");
  const onCloseLinked = () => setParams(previous => { previous.delete("id"); return previous; }, { replace: true });
  const [view, setView] = useState<"schedule" | "archive">("schedule");
  const { settings } = useSettings();
  const { language, locale, t } = useI18n(settings.language);

  return (
    <PageFrame
      testId="routines-page"
      title={t({ ko: "루틴", en: "Routines", ja: "ルーチン", zh: "例程" })}
      actions={
        <div className="flex flex-wrap items-center gap-2">
          <GlobalStopButton t={t} localeTag={locale} />
          <SegmentedControl
            aria-label={t({ ko: "루틴 보기", en: "Routine view", ja: "ルーチン表示", zh: "例程视图" })}
            variant="tray"
            value={autoOpenCreate ? "schedule" : view}
            onChange={setView}
            options={[
              { value: "schedule", label: t({ ko: "시간표", en: "Timetable", ja: "スケジュール", zh: "排程" }) },
              { value: "archive", label: t({ ko: "실행 기록", en: "Run history", ja: "実行履歴", zh: "运行存档" }) },
            ]}
          />
        </div>
      }
    >
      <RoutinesTimelineWidget linkedId={linkedId} onCloseLinked={onCloseLinked} archive={view === "archive" && !autoOpenCreate} t={t} localeTag={locale} language={language}
        autoOpenCreate={autoOpenCreate} onAutoOpenConsumed={() => { setView("schedule"); onAutoOpenConsumed?.(); }} />
    </PageFrame>
  );
}
