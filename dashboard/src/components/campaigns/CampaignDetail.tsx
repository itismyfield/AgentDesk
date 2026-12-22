import { X } from "lucide-react";
import { useState, type ReactNode } from "react";
import { IconButton } from "../../kit/free/icon-button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { Drawer } from "../common/overlay/Drawer";
import { DrawerDockContext } from "../common/overlay/DrawerDock";
import { MeterBar, StatusDot, type DotTone } from "../common/KitPrimitives";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { CAMPAIGN_SCOPE, type Tr } from "./campaignPresentation";
import type { CampaignDetailView } from "./relationsEditorModel";
import { DetailDockPane, useDetailDock } from "./TaskListParts";
import { TaskScreen } from "./TaskScreen";

/** The open project: title, one summary line, then its views. A task opens in a drawer, docked when there is room, or on its own screen on phones. */
export default function CampaignDetail({ title, status, summary, progress, actions, notes, description, overview, relations, board, pipeline, view: viewProp, onViewChange, task, onCloseTask, tr }: {
  title: string; status: { tone: DotTone; label: string }; summary: string; progress: { ratio: number; percent: number };
  actions?: ReactNode; notes?: ReactNode; description?: ReactNode;
  overview: (controls: string | undefined) => ReactNode; relations?: ReactNode; board?: (controls: string | undefined) => ReactNode; pipeline?: ReactNode;
  view?: CampaignDetailView; onViewChange?: (view: CampaignDetailView) => void;
  task: { id: string; label: string; body: ReactNode } | null; onCloseTask: () => void;
  tr: Tr;
}) {
  const [innerView, setInnerView] = useState<CampaignDetailView>("overview");
  const requested = viewProp ?? innerView;
  const view: CampaignDetailView =
    (requested === "relations" && !relations) ||
    (requested === "board" && !board) ||
    (requested === "pipeline" && !pipeline)
      ? "overview"
      : requested;
  const changeView = (next: CampaignDetailView) => {
    if (viewProp === undefined) setInnerView(next);
    onViewChange?.(next);
  };
  const phone = useIsMobile();
  const dock = useDetailDock();
  const controls = dock.dock ? dock.id : undefined;
  const close = () => {
    const opener = task && [...(dock.root.current?.querySelectorAll<HTMLElement>("[data-task-id]") ?? [])].find((element) => element.dataset.taskId === task.id);
    onCloseTask();
    opener?.focus({ preventScroll: true });
  };
  return <div ref={dock.root} className="campaign-detail grid min-w-0 content-start gap-4" style={task ? dock.rootStyle : undefined}>
    <header className="grid min-w-0 gap-2.5">
      <div className="flex min-w-0 items-start gap-3">
        <h2 className="campaign-detail-title m-0 min-w-0 flex-1 !text-[19px] !leading-7 !font-semibold tracking-[-0.015em] text-[var(--fg)] [overflow-wrap:anywhere]">{title}</h2>
        {actions ? <div className="shrink-0">{actions}</div> : null}
      </div>
      <div className="campaign-detail-status flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5 text-[13px] leading-5 text-[var(--fg-dim)]">
        <span className="flex items-center gap-1.5 text-[var(--fg)]"><StatusDot tone={status.tone} />{status.label}</span>
        <MeterBar ratio={progress.ratio} tone="ok" className="w-32" />
        <span className="font-medium text-[var(--fg)] tabular-nums">{progress.percent}%</span>
        <span className="tabular-nums">{summary}</span>
      </div>
      {description}
      {notes}
    </header>
    {(relations || board || pipeline) && <div className="w-full border-b border-[var(--line-soft)] sm:max-w-none">
      <div className="w-full sm:w-96">
        <SegmentedControl<CampaignDetailView> kind="tabs" variant="underline" fullWidth size="sm" aria-label={tr("프로젝트 보기", "Project view")} value={view} onChange={changeView}
          options={[{ value: "overview", label: tr("현황", "Overview") }, ...board ? [{ value: "board" as const, label: tr("보드", "Board") }] : [],
            ...relations ? [{ value: "relations" as const, label: tr("타임라인", "Timeline") }] : [], ...pipeline ? [{ value: "pipeline" as const, label: tr("파이프라인", "Pipeline") }] : []]} />
      </div>
    </div>}
    {relations && view === "relations" ? relations : board && view === "board" ? board(controls) : pipeline && view === "pipeline" ? pipeline : overview(controls)}
    {task && <DetailDockPane dock={dock} label={tr("선택 작업", "Selected task")} empty={null} />}
    {task && phone && <TaskScreen campaign={title} label={task.label} onClose={onCloseTask} tr={tr}>{task.body}</TaskScreen>}
    <DrawerDockContext.Provider value={dock.dock}>
      {task && !phone && <Drawer open onClose={close} ariaLabel={tr("선택 작업", "Selected task")} width="min(520px, 100vw)">
        <div className={`${CAMPAIGN_SCOPE} campaign-inspector min-w-0 gap-3 text-sm [overflow-wrap:anywhere]`}>
          <div className="campaign-inspector-header flex items-center justify-between gap-3 border-b border-[var(--line-soft)] pb-2 text-xs text-[var(--fg-muted)]">
            <span className="tabular-nums">{task.label}</span>
            <IconButton icon={<X aria-hidden />} label={tr("상세 닫기", "Close details")} onClick={close} />
          </div>
          {task.body}
        </div>
      </Drawer>}
    </DrawerDockContext.Provider>
  </div>;
}
