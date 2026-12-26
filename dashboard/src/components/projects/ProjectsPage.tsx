import { useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { ChevronLeft, ExternalLink, Lock, X } from "lucide-react";
import { useCallback, useEffect, useRef } from "react";
import { Link, useSearchParams } from "react-router";
import { isMissing } from "../../api/projects";
import { PageFrame } from "../../app/PageFrame";
import { IconButton } from "../../kit/free/icon-button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { CardBoundary } from "../common/CardBoundary";
import { Cap, CardSkeleton, KitCard, MeterBar, StatusDot } from "../common/KitPrimitives";
import { Drawer } from "../common/overlay/Drawer";
import { DrawerDockContext } from "../common/overlay/DrawerDock";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { DetailDockPane, useDetailDock } from "./detailDock";
import PipelineEditor from "./PipelineEditor";
import { PipelineHistory } from "./PipelineHistory";
import ProjectBoard from "./ProjectBoard";
import ProjectControls from "./ProjectControls";
import { ProjectItemPanel } from "./ProjectItemPanel";
import ProjectList from "./ProjectList";
import ProjectTaskList from "./ProjectTaskList";
import { boardOptions, readMoreFinished, useProject, useProjects, type Board } from "./projectQueries";
import { PROJECTS_PATH, countsLine, percent, progressOf, projectStatusLabel, projectTone, type ProjectView, type Tr } from "./projectView";
import { WorkspaceSwitcher } from "./WorkspaceSwitcher";
import { useProjectScope } from "./workspaces";

const isView = (value: string | null): value is ProjectView => value === "list" || value === "pipeline" || value === "board";

function ProjectIndex({ isKo, tr }: { isKo: boolean; tr: Tr }) {
  const phone = useIsMobile();
  const scope = useProjectScope();
  const query = useProjects();
  return (
    <PageFrame title={tr("프로젝트", "Projects")} testId="projects-page" actions={phone ? <WorkspaceSwitcher isKo={isKo} /> : null}>
      <div className="grid min-w-0 gap-4">
        {query.isError ? (
          <SectionErrorRetry
            message={query.data ? tr("최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh. Showing what was last read.") : tr("프로젝트를 불러오지 못했어요.", "Could not load projects.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={() => void query.refetch()}
          />
        ) : null}
        {query.data ? <ProjectList projects={scope ? scope.projects : query.data} workspaceName={scope?.workspace.name ?? "AgentDesk"} isKo={isKo} tr={tr} />
          : query.isError ? null : <KitCard><CardSkeleton label={tr("프로젝트를 불러오는 중", "Loading projects")} /></KitCard>}
      </div>
    </PageFrame>
  );
}

function ProjectWork({ query, projectId, view, selectedId, onOpen, onClose, language, tr }: {
  query: UseQueryResult<Board, unknown>; projectId: string; view: "board" | "list"; selectedId: string | null; onOpen: (id: string) => void; onClose: () => void; language: string; tr: Tr;
}) {
  const client = useQueryClient();
  const project = useProject(projectId).data;
  const dock = useDetailDock();
  const controls = dock.dock ? dock.id : undefined;
  if (!project) return null;
  const close = () => {
    const opener = [...(dock.root.current?.querySelectorAll<HTMLElement>("[data-task-id]") ?? [])].find((element) => element.dataset.taskId === selectedId);
    onClose();
    opener?.focus({ preventScroll: true });
  };
  const moreFinished = () => void readMoreFinished(client, projectId).catch(() => client.invalidateQueries({ queryKey: boardOptions(client, projectId).queryKey }));
  const View = view === "list" ? ProjectTaskList : ProjectBoard;
  const label = tr("선택한 작업", "Selected task");
  const states = new Map(project.controls?.tasks.map((task) => [task.id, task]));
  const board = query.data && { ...query.data, items: query.data.items.map((item) => {
    const observation = states.get(item.id);
    return observation?.revision === item.revision ? { ...item, observation } : item;
  }) };
  return (
    <div ref={dock.root} className="grid min-w-0 content-start gap-3" style={selectedId ? dock.rootStyle : undefined}>
      {query.isError ? (
        <SectionErrorRetry
          message={query.data ? tr("작업의 최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh the tasks. Showing what was last read.") : tr("작업을 불러오지 못했어요.", "Could not load the tasks.")}
          retryLabel={tr("다시 시도", "Retry")}
          onRetry={() => void query.refetch()}
        />
      ) : null}
      {board ? <View project={project} board={board} selectedId={selectedId} controls={controls} onOpen={onOpen} onMoreFinished={moreFinished} language={language} tr={tr} />
        : query.isError ? null : <KitCard><CardSkeleton label={tr("작업을 불러오는 중", "Loading tasks")} /></KitCard>}
      {selectedId ? <DetailDockPane dock={dock} label={label} /> : null}
      <DrawerDockContext.Provider value={dock.dock}>
        {selectedId ? (
          <Drawer open onClose={close} ariaLabel={label} width="min(520px, 100vw)">
            {dock.dock ? <div className="-mt-1 mb-1 flex justify-end"><IconButton variant="ghost" size="sm" icon={<X aria-hidden />} label={tr("상세 닫기", "Close details")} onClick={close} /></div> : null}
            <CardBoundary key={selectedId} name={tr("작업 내용", "the task")} isKo={language === "ko"}>
              <ProjectItemPanel project={project} id={selectedId} listed={board?.items.find((item) => item.id === selectedId)} language={language} tr={tr} />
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
  const board = useQuery({ ...boardOptions(client, id), enabled: !!project && view !== "pipeline" });
  const scope = useProjectScope();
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
    if (key === "view") next.delete("item");
    return next;
  }, { replace });
  const missing = isMissing(query.error);
  const progress = project ? progressOf(project) : 0;

  return (
    <div data-testid="projects-page" className="h-full min-w-0 overflow-y-auto bg-[var(--bg)] text-[var(--fg)]">
      <div className="grid min-w-0 gap-4 px-4 pt-3 pb-8 sm:px-6 sm:pt-5">
        {phone ? <Link to={PROJECTS_PATH} className="flex min-h-11 w-fit items-center gap-1 text-[13px] text-[var(--fg-muted)]"><ChevronLeft size={16} aria-hidden />{tr("프로젝트", "Projects")}</Link> : null}
        {missing ? (
          <div className="grid justify-items-center gap-2 py-16 text-center">
            <strong className="text-[14.5px]">{tr("이 프로젝트를 찾을 수 없어요.", "This project was not found.")}</strong>
            <Link to={PROJECTS_PATH} className="text-xs text-[var(--accent-fg)] underline">{tr("전체 프로젝트 보기", "See all projects")}</Link>
          </div>
        ) : query.isError ? (
          <SectionErrorRetry message={tr("프로젝트의 최신 상태를 읽지 못했어요.", "Could not refresh the project.")} retryLabel={tr("다시 시도", "Retry")} onRetry={() => void query.refetch()} />
        ) : !project ? <KitCard><CardSkeleton label={tr("프로젝트를 불러오는 중", "Loading the project")} /></KitCard> : null}
        {project && !missing ? (
          <>
            <header className="grid min-w-0 gap-2">
              <h1 className="m-0 flex min-w-0 items-center gap-2 text-[19px] leading-7 font-semibold tracking-[-0.015em] [overflow-wrap:anywhere]">
                {project.name}
                {project.private ? <Lock size={14} role="img" aria-label={tr("비공개", "Private")} className="shrink-0 text-[var(--fg-faint)]" /> : null}
              </h1>
              <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5 text-[13px] leading-5 text-[var(--fg-dim)]">
                <span className="flex items-center gap-1.5 text-[var(--fg)]"><StatusDot tone={projectTone(project)} />{projectStatusLabel(project, tr)}</span>
                <MeterBar ratio={progress} tone="ok" className="w-32" />
                <span className="font-medium text-[var(--fg)] tabular-nums">{percent(progress)}%</span>
                <span className="tabular-nums">{countsLine(project, tr)}</span>
                {project.umbrella_issue ? (
                  <a href={project.umbrella_issue.url} target="_blank" rel="noopener noreferrer" className="inline-flex items-center gap-1 text-[var(--accent-fg)] hover:underline pointer-coarse:min-h-11">
                    #{project.umbrella_issue.number}<ExternalLink size={12} aria-hidden />
                  </a>
                ) : null}
              </div>
              {project.description ? <Cap className="max-w-[72ch] whitespace-pre-wrap">{project.description}</Cap> : null}
              {project.sources.github.status !== "ok" ? (
                <Cap className="whitespace-pre-wrap [overflow-wrap:anywhere]">
                  {project.sources.github.error?.message ?? tr("GitHub 정보가 최신이 아닐 수 있어요.", "GitHub details may be out of date.")}
                </Cap>
              ) : null}
              {project.controls && project.status !== "archived" ? (
                <ProjectControls project={project} tr={tr} observed={query.dataUpdatedAt} connected={wsConnected} stale={query.isError || query.isStale || query.isFetching || board.isError || board.isStale || board.isFetching} />
              ) : null}
            </header>
            <div className="w-full border-b border-[var(--line-soft)]">
              <div className="w-full sm:w-80">
                <SegmentedControl<ProjectView>
                  kind="tabs"
                  variant="underline"
                  fullWidth
                  size="sm"
                  aria-label={tr("프로젝트 보기", "Project view")}
                  value={view}
                  onChange={(next) => update("view", next === "board" ? null : next, true)}
                  options={[
                    { value: "board", label: tr("보드", "Board") },
                    { value: "list", label: tr("목록", "List") },
                    { value: "pipeline", label: tr("파이프라인", "Pipeline") },
                  ]}
                />
              </div>
            </div>
            <CardBoundary key={view} name={view === "pipeline" ? tr("파이프라인", "the pipeline") : tr("작업", "tasks")} isKo={isKo}>
              {view === "pipeline" ? <PipelineEditor projectId={id} isKo={isKo} tr={tr} />
                : <ProjectWork query={board} projectId={id} view={view} selectedId={params.get("item")} onOpen={(item) => update("item", item, Boolean(params.get("item")))} onClose={() => update("item", null, true)} language={language} tr={tr} />}
            </CardBoundary>
            {view === "pipeline" ? (
              <CardBoundary name={tr("정의 이력", "the definition history")} isKo={isKo}><PipelineHistory projectId={id} isKo={isKo} tr={tr} /></CardBoundary>
            ) : null}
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
