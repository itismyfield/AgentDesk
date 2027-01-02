import { onlineManager, useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { ChevronLeft, ExternalLink, Lock, X } from "lucide-react";
import { useCallback, useEffect, useRef, useSyncExternalStore } from "react";
import { Link, useSearchParams } from "react-router";
import { isMissing } from "../../api/projects";
import { PageFrame } from "../../app/PageFrame";
import { IconButton } from "../../kit/free/icon-button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { addDays, seoulDate, seoulInstant } from "../../lib/seoulTime";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { CardBoundary } from "../common/CardBoundary";
import { Cap, CardSkeleton, KitCard, MeterBar, StatusDot } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { useChildDraftGuard } from "../../lib/useDraftLeaveGuard";
import { DiscardEditsDialog } from "../common/DiscardEditsDialog";
import { DrawerDockContext } from "../common/overlay/DrawerDock";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { DetailDockPane, useDetailDock } from "./detailDock";
import PipelineEditor from "./PipelineEditor";
import { PipelineHistory } from "./PipelineHistory";
import ProjectBoard from "./ProjectBoard";
import ProjectControls from "./ProjectControls";
import { ProjectItemPanel } from "./ProjectItemPanel";
import ProjectOrder from "./ProjectOrder";
import ProjectList from "./ProjectList";
import { ProjectTimeline, TimelinePath } from "./ProjectTimeline";
import ProjectTaskList from "./ProjectTaskList";
import { boardOptions, readMoreFinished, useProject, useProjects, useWorkspaces, type Board } from "./projectQueries";
import { PROJECTS_PATH, countsLine, progressOf, projectState, timelineSearch, type ProjectView, type Tr } from "./projectView";
import { WorkspaceFolders } from "./WorkspaceFolders";
import { WorkspaceSwitcher } from "./WorkspaceSwitcher";
import { useProjectScope } from "./workspaces";

const subscribe = (listener: () => void) => onlineManager.subscribe(listener);
const isView = (value: string | null): value is ProjectView => value === "timeline" || value === "list" || value === "order" || value === "pipeline" || value === "board";

function ProjectIndex({ isKo, tr }: { isKo: boolean; tr: Tr }) {
  const phone = useIsMobile();
  const scope = useProjectScope();
  const query = useProjects();
  const workspaces = useWorkspaces();
  const [params, setParams] = useSearchParams();
  const timeline = params.get("view") === "timeline";
  const folders = params.get("view") === "folders";
  const ws = params.get("ws") || scope?.workspace.id || "agentdesk";
  const space = workspaces.data?.find((entry) => entry.id === ws);
  useEffect(() => {
    if (!timeline) return;
    if (!params.get("ws")) setParams(timelineSearch(params, { ws }), { replace: true });
    if (scope && scope.workspace.id !== ws && scope.workspaces.some((entry) => entry.id === ws)) scope.selectWorkspace(ws);
  }, [timeline, scope, params, setParams, ws]);
  return (
    <PageFrame title={tr("프로젝트", "Projects")} description={tr("프로젝트마다 작업과 절차를 봐요.", "View work and workflows by project.")} testId="projects-page" actions={phone ? <WorkspaceSwitcher isKo={isKo} /> : null}>
      <div className="grid min-w-0 gap-4">
        <div className="w-full border-b border-[var(--line-soft)]">
          <div className="w-full sm:w-[360px]">
            <SegmentedControl kind="tabs" variant="underline" fullWidth size="sm" aria-label={tr("프로젝트 보기", "Project view")}
              value={timeline ? "timeline" : folders ? "folders" : "list"}
              onChange={(next) => setParams(next === "timeline" ? timelineSearch(params, { ws }) : next === "folders" ? { view: next } : {}, { replace: true })}
              options={[{ value: "list", label: tr("목록", "List") }, { value: "timeline", label: tr("타임라인", "Timeline") }, { value: "folders", label: tr("작업 폴더", "Work folders") }]} />
          </div>
        </div>
        {workspaces.isError ? <p role="alert">{tr("등록된 작업공간을 확인할 수 없어요. 연결 또는 권한을 확인해 주세요.", "Could not check registered workspaces. Check connectivity or access.")}</p>
          : workspaces.data && !workspaces.data.some((space) => space.decision_agent) ? <p role="status">{tr("프로젝트를 만들려면 결정 에이전트가 있는 작업공간을 먼저 등록해 주세요.", "Register a workspace with a decision agent before creating a project.")}</p> : null}
        {query.isError && !folders ? (
          <SectionErrorRetry
            message={query.data ? tr("최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh. Showing what was last read.") : tr("프로젝트를 불러오지 못했어요.", "Could not load projects.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={() => void query.refetch()}
          />
        ) : null}
        {folders ? space?.decision_agent ? <WorkspaceFolders key={space.id} workspace={space} tr={tr} />
          : space ? <p role="status">{tr("설정에 등록된 작업공간만 작업 폴더를 바꿀 수 있어요.", "Only a workspace registered in the settings can change its work folders.")}</p>
          : workspaces.isPending ? <KitCard><CardSkeleton label={tr("작업공간을 불러오는 중", "Loading the workspace")} /></KitCard> : null
          : query.data && timeline ? <ProjectTimeline ws={ws} projects={query.data.filter((p) => p.workspace_id === ws)} tr={tr} />
          : query.data ? <ProjectList projects={scope ? scope.projects : query.data} workspaceName={scope?.workspace.name ?? "AgentDesk"} isKo={isKo} tr={tr} />
          : query.isError ? null : <KitCard><CardSkeleton label={tr("프로젝트를 불러오는 중", "Loading projects")} /></KitCard>}
      </div>
    </PageFrame>
  );
}

const todayInSeoul = () => seoulDate(Date.now());

function subscribeToSeoulDate(notify: () => void) {
  const schedule = () => {
    const midnight = seoulInstant(addDays(todayInSeoul(), 1), "00:00");
    return window.setTimeout(refresh, Date.parse(midnight) - Date.now());
  };
  function refresh() {
    window.clearTimeout(timer);
    timer = schedule();
    notify();
  }
  let timer = schedule();
  document.addEventListener("visibilitychange", refresh);
  return () => {
    window.clearTimeout(timer);
    document.removeEventListener("visibilitychange", refresh);
  };
}

function ProjectWork({ query, projectId, view, selectedId, onOpen, onClose, language, tr, connected, online, locked }: {
  query: UseQueryResult<Board, unknown>; projectId: string; view: "board" | "list" | "order"; selectedId: string | null; onOpen: (id: string) => void; onClose: () => void; language: string; tr: Tr; connected: boolean; online: boolean; locked: boolean;
}) {
  const client = useQueryClient();
  const project = useProject(projectId).data;
  const today = useSyncExternalStore(subscribeToSeoulDate, todayInSeoul);
  const dock = useDetailDock();
  const controls = dock.dock ? dock.id : undefined;
  if (!project) return null;
  const close = () => {
    const opener = [...(dock.root.current?.querySelectorAll<HTMLElement>("[data-task-id]") ?? [])].find((element) => element.dataset.taskId === selectedId);
    onClose();
    opener?.focus({ preventScroll: true });
  };
  const moreFinished = () => void readMoreFinished(client, projectId).catch(() => client.invalidateQueries({ queryKey: boardOptions(client, projectId).queryKey }));
  const View = view === "list" ? ProjectTaskList : view === "order" ? ProjectOrder : ProjectBoard;
  const label = tr("선택한 일감", "Selected item");
  const board = query.data;
  return (
    <div ref={dock.root} className="grid min-w-0 content-start gap-3" style={selectedId ? dock.rootStyle : undefined}>
      {query.isError ? (
        <SectionErrorRetry
          message={query.data ? tr("일감의 최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh the items. Showing what was last read.") : tr("일감을 불러오지 못했어요.", "Could not load the items.")}
          retryLabel={tr("다시 시도", "Retry")}
          onRetry={() => void query.refetch()}
        />
      ) : null}
      {board ? <View project={project} board={board} selectedId={selectedId} controls={controls} onOpen={onOpen} onMoreFinished={moreFinished} today={today} language={language} tr={tr} />
        : query.isError ? null : <KitCard><CardSkeleton label={tr("일감을 불러오는 중", "Loading items")} /></KitCard>}
      {selectedId ? <DetailDockPane dock={dock} label={label} /> : null}
      <DrawerDockContext.Provider value={dock.dock}>
        {selectedId ? (
          <Drawer open onClose={close} ariaLabel={label} width="min(520px, 100vw)">
            <div className="-mt-1 mb-1 flex justify-end"><IconButton key={selectedId} autoFocus variant="ghost" size="sm" icon={<X aria-hidden />} label={tr("상세 닫기", "Close details")} onClick={close} /></div>
            <CardBoundary key={selectedId} name={tr("일감 내용", "the item")} isKo={language === "ko"}>
              <ProjectItemPanel project={project} id={selectedId} listed={board?.items.find((item) => item.id === selectedId)} today={today} language={language} tr={tr} connected={connected} online={online} locked={locked} />
            </CardBoundary>
          </Drawer>
        ) : null}
      </DrawerDockContext.Provider>
    </div>
  );
}

function ProjectDetail({ id, language, tr, wsConnected }: { id: string; wsConnected: boolean; language: string; tr: Tr }) {
  const isKo = language === "ko";
  const phone = useIsMobile();
  const [params, setParams] = useSearchParams();
  const requested = params.get("view");
  const view: ProjectView = isView(requested) ? requested : "board";
  const query = useProject(id);
  const project = query.data;
  const client = useQueryClient();
  const board = useQuery({ ...boardOptions(client, id), enabled: !!project && (view === "board" || view === "list" || view === "order") });
  const online = useSyncExternalStore(subscribe, () => onlineManager.isOnline());
  const stale = query.isError || query.isStale || query.isFetching || board.isError || board.isStale || board.isFetching;
  const locked = !wsConnected || !online || stale;
  const scope = useProjectScope();
  const guard = useChildDraftGuard();
  const placed = useRef(false);
  useEffect(() => {
    if (!project || !scope || placed.current) return;
    placed.current = true;
    if (project.workspace_id !== scope.workspace.id) scope.selectWorkspace(project.workspace_id);
  }, [project, scope]);

  const update = (key: "view" | "item", value: string | null, replace: boolean) => setParams((previous) => {
    const next = new URLSearchParams(previous);
    if (value === null) next.delete(key);
    else next.set(key, value);
    if (key === "view") {
      next.delete("item");
      next.delete("focus");
    }
    return next;
  }, { replace });
  const missing = isMissing(query.error);
  const state = project && projectState(project, tr);
  const focused = view === "timeline" && Boolean(params.get("focus"));

  return (
    <div data-testid="projects-page" className="h-full min-w-0 overflow-y-auto bg-[var(--bg)] text-[var(--fg)]">
      <div className="grid min-w-0 gap-3 px-4 pt-1 pb-8 sm:px-6 min-[900px]:gap-4 min-[900px]:pt-5">
        {view === "timeline" && project ? <TimelinePath project={project} tr={tr} /> : phone && (!project || missing) ? <Link to={PROJECTS_PATH} className="flex min-h-11 w-fit items-center gap-1 text-[13px] text-[var(--fg-muted)]"><ChevronLeft size={16} aria-hidden />{tr("프로젝트", "Projects")}</Link> : null}
        {missing ? (
          <div className="grid justify-items-center gap-2 py-16 text-center">
            <strong className="text-[14.5px]">{tr("이 프로젝트를 찾을 수 없어요.", "This project was not found.")}</strong>
            <Link to={PROJECTS_PATH} className="text-xs text-[var(--accent-fg)] underline">{tr("전체 프로젝트 보기", "See all projects")}</Link>
          </div>
        ) : query.isError ? (
          <SectionErrorRetry message={tr("프로젝트의 최신 상태를 읽지 못했어요.", "Could not refresh the project.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
        ) : !project ? <KitCard><CardSkeleton label={tr("프로젝트를 불러오는 중", "Loading the project")} /></KitCard> : null}
        {project && state && !missing ? (
          <>
            <header className={focused ? "hidden" : "grid min-w-0 gap-2 max-[899px]:grid-cols-[minmax(0,1fr)_auto]"}>
              <div className="flex min-w-0 items-center">
                {phone && view !== "timeline" ? <Link to={PROJECTS_PATH} aria-label={tr("전체 프로젝트 보기", "See all projects")} className="-ml-3 grid size-11 shrink-0 place-items-center text-[var(--fg-muted)]"><ChevronLeft size={20} aria-hidden /></Link> : null}
                <h1 className="m-0 flex min-w-0 items-center gap-2 text-[19px] leading-7 font-semibold tracking-[-0.015em] [overflow-wrap:anywhere]">
                  {project.name}
                  {project.private ? <Lock size={14} role="img" aria-label={tr("비공개", "Private")} className="shrink-0 text-[var(--fg-faint)]" /> : null}
                </h1>
              </div>
              <div className="col-span-full grid min-w-0 gap-2">
                <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5 text-[13px] leading-5 text-[var(--fg-dim)]">
                  <span className="flex items-center gap-1.5 text-[var(--fg)]"><StatusDot tone={state.tone} />{state.text}</span>
                  <MeterBar ratio={progressOf(project)} tone="ok" className="w-32 max-[899px]:w-20" />
                  <span className="tabular-nums">{countsLine(project, tr, phone && (view === "board" || view === "list" || view === "order"))}</span>
                  {project.umbrella_issue ? (
                    <a href={project.umbrella_issue.url} target="_blank" rel="noopener noreferrer" className="relative inline-flex items-center gap-1 text-[var(--accent-fg)] hover:underline after:absolute after:-inset-3">
                      #{project.umbrella_issue.number}<ExternalLink size={12} aria-hidden />
                    </a>
                  ) : null}
                </div>
                {project.controls?.waiting_reason && <Cap role="status">{project.controls.waiting_reason}</Cap>}
                {view !== "timeline" && project.goals?.map(goal => (
                  <Cap key={goal.id} className="max-w-[72ch]">
                    {goal.text} {goal.op} {goal.value} · {goal.measured == null ? tr("아직 잰 값 없음", "Not measured yet") : tr(`잰 값 ${goal.measured}`, `Measured ${goal.measured}`)} · {goal.status}
                  </Cap>
                ))}
                {view !== "timeline" && project.description ? <Cap className="max-w-[72ch] whitespace-pre-wrap">{project.description}</Cap> : null}
                {!["ok", "disabled"].includes(project.sources.github.status) ? (
                  <Cap className="whitespace-pre-wrap [overflow-wrap:anywhere]">
                    {project.sources.github.error?.message ?? tr("GitHub 정보가 최신이 아닐 수 있어요.", "GitHub details may be out of date.")}
                  </Cap>
                ) : null}
              </div>
              {project.controls && project.status !== "archived" ? (
                <div hidden={view === "timeline"} className="min-w-0 max-[899px]:contents">
                  <ProjectControls project={project} tr={tr} observed={query.dataUpdatedAt} connected={wsConnected} online={online} locked={locked} />
                </div>
              ) : null}
            </header>
            <div hidden={focused} className="w-full border-b border-[var(--line-soft)]">
              <div className="w-full sm:w-[440px]">
                <SegmentedControl<ProjectView>
                  kind="tabs"
                  variant="underline"
                  fullWidth
                  size="sm"
                  className="max-[899px]:[--aui-segmented-control-clean-px:4px]!"
                  aria-label={tr("프로젝트 보기", "Project view")}
                  value={view}
                  onChange={(next) => guard.confirmLeave(() => update("view", next === "board" ? null : next, true))}
                  options={[
                    { value: "board", label: tr("보드", "Board") },
                    { value: "list", label: tr("목록", "List") },
                    { value: "order", label: tr("순서", "Order") },
                    { value: "timeline", label: tr("타임라인", "Timeline") },
                    { value: "pipeline", label: tr("파이프라인", "Pipeline") },
                  ]}
                />
              </div>
            </div>
            <CardBoundary key={view} name={view === "pipeline" ? tr("파이프라인", "the pipeline") : tr("일감", "items")} isKo={isKo}>
              {view === "timeline" ? <ProjectTimeline project={project} tr={tr} />
                : view === "pipeline" ? <PipelineEditor key={project.id} project={project} locked={locked} isKo={isKo} tr={tr} report={guard.report} />
                : <ProjectWork query={board} projectId={id} view={view} selectedId={params.get("item")} onOpen={(item) => update("item", item, Boolean(params.get("item")))} onClose={() => update("item", null, true)} language={language} tr={tr} connected={wsConnected} online={online} locked={locked} />}
            </CardBoundary>
            {view === "pipeline" ? (
              <CardBoundary name={tr("정의 이력", "the definition history")} isKo={isKo}><PipelineHistory projectId={id} isKo={isKo} tr={tr} /></CardBoundary>
            ) : null}
            <DiscardEditsDialog guard={guard} tr={tr} />
          </>
        ) : null}
      </div>
    </div>
  );
}

export default function ProjectsPage({ language, wsConnected = false }: { language: string; wsConnected?: boolean }) {
  const isKo = language === "ko";
  const tr = useCallback<Tr>((ko, en) => (isKo ? ko : en), [isKo]);
  const [params] = useSearchParams();
  const id = params.get("id");
  return id ? <ProjectDetail wsConnected={wsConnected} key={id} id={id} language={language} tr={tr} /> : <ProjectIndex isKo={isKo} tr={tr} />;
}
