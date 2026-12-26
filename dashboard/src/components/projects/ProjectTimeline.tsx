import { useQuery } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { useState } from "react";
import { Link, useSearchParams } from "react-router";
import { projectTimeline, type Project } from "../../api/projects";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { WorkflowRunTimeline, type RunState } from "../../kit/pro/workflow-run-timeline";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, StatusDot } from "../common/KitPrimitives";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { timelineKey } from "./projectQueries";
import { PROJECTS_PATH, projectPath, timelineSearch, type Tr } from "./projectView";
import { duration, itemTimeline, periods, projectRows, workspaceRows, type Period } from "./timeline";
import "./timeline.css";

export function TimelinePath({ project, tr }: { project: Project; tr: Tr }) {
  const [params] = useSearchParams();
  const phone = useIsMobile();
  const focus = params.get("focus");
  const up = `${PROJECTS_PATH}?${timelineSearch(params, { ws: project.workspace_id })}`;
  const parent = `${PROJECTS_PATH}?${timelineSearch(params, { id: project.id })}`;
  const projects = tr("프로젝트", "Projects");
  return (
    <nav aria-label={tr("현재 위치", "Breadcrumb")} className="flex min-w-0 flex-wrap items-center gap-1.5 text-[13px] text-[var(--fg-muted)] [overflow-wrap:anywhere]">
      {phone ? <Link className="flex min-h-11 items-center gap-1" to={focus ? parent : up}>
        <ChevronLeft size={16} aria-hidden className="shrink-0" />{focus ? project.name : projects}
      </Link> : <>
        <Link className="text-[var(--accent-fg)]" to={up}>{projects}</Link><ChevronRight size={14} aria-hidden />
        {focus ? <>
          <Link className="text-[var(--accent-fg)]" to={parent}>{project.name}</Link><ChevronRight size={14} aria-hidden />
          <span>{focus.replace(/^issue-(\d+)$/, "#$1")}</span>
        </> : <span>{project.name}</span>}
      </>}
    </nav>
  );
}

type Props = { tr: Tr } & ({ project: Project } | { ws: string; projects: Project[] });

export function ProjectTimeline(props: Props) {
  const { tr } = props;
  const [params, setParams] = useSearchParams();
  const workspace = "ws" in props;
  const scope = workspace ? { workspace: props.ws } : { project: props.project.id };
  const focus = workspace ? null : params.get("focus");
  const requested = params.get("range");
  const range: Period = requested === "6h" || requested === "3d" || requested === "7d" ? requested : "24h";
  const span = periods[range];
  const [initial] = useState(Date.now);
  const end = Date.parse(params.get("end") ?? "");
  const past = end > 0 && end < initial ? end : null;
  const query = useQuery({
    queryKey: [...timelineKey, scope, range, past],
    queryFn: async ({ signal }) => {
      const to = past ?? Date.now();
      const from = to - span;
      return { to, items: await projectTimeline(scope, from, to, signal) };
    },
    retry: false,
    refetchInterval: past ? false : 60_000,
  });
  const to = query.data?.to ?? past ?? initial;
  const window = { from: to - span, to };
  const items = query.data?.items ?? [];
  const item = focus ? items.find((it) => it.id === focus) : undefined;
  const detail = item && itemTimeline(item, window, tr);
  const rows = workspace ? workspaceRows(props.projects, items, window, tr) : focus ? detail?.stages ?? []
    : projectRows(items.flatMap((it) => itemTimeline(it, window, tr) ?? []));
  const inactive = (workspace ? props.projects.length : items.length) - rows.length;
  const padding = detail ? Math.max(60_000, detail.summary[0] * 0.02) : 0;
  const change = (key: string, value: string | null) => {
    const next = new URLSearchParams(params);
    if (value) next.set(key, value);
    else next.delete(key);
    setParams(next);
  };
  const shift = (direction: number) => {
    const next = to + span * direction;
    change("end", next >= Date.now() - 60_000 ? null : new Date(next).toISOString());
  };
  const open = (id: string) => setParams(timelineSearch(params, workspace ? { id } : { id: props.project.id, focus: id }));
  const retry = () => void query.refetch();
  const states: Record<RunState, string> = {
    done: tr("끝남", "Done"), scheduled: tr("대기", "Waiting"), running: tr("진행 중", "Running"),
    failed: tr("실패", "Failed"), "needs-you": tr("결정 대기", "Decision needed"),
  };
  const totals = [tr("걸린 시간", "Elapsed"), tr("작업", "Work"), tr("검사·배포", "Checks & deploy"), tr("대기", "Waiting")];
  const empty = workspace ? tr("이 기간에 움직인 프로젝트가 없어요", "No active projects in this period")
    : !focus ? tr("이 기간에 움직인 일감이 없어요", "No active items in this period")
    : !item ? tr("이 일감을 찾을 수 없어요.", "Item not found.")
    : !item.first_at || detail ? tr("아직 시작하지 않았어요", "Not started yet")
    : tr("이 기간에는 이 일감이 움직이지 않았어요", "This item was inactive in this period");
  const state = detail?.row.state;
  return (
    <div className="grid min-w-0 gap-3 [overflow-wrap:anywhere]">
      {item && <>
        <h1 className="m-0 text-[19px] leading-7 font-semibold">{detail?.row.label ?? item.title}</h1>
        <div className="flex flex-wrap items-center gap-2 text-[13px]">
          <Cap>{item.issue_number ? `#${item.issue_number}` : item.id}</Cap>
          {state && <><StatusDot tone={state === "done" ? "ok" : state === "failed" ? "err" : state === "needs-you" ? "warn" : state === "running" ? "info" : "neutral"} />{states[state]}</>}
          <Link className="text-[var(--accent-fg)]" to={projectPath(item.project_id, item.id)}>{tr("일감 내용 보기", "View item")}</Link>
        </div>
        {detail && <dl className="m-0 grid max-w-[640px] grid-cols-4 divide-x divide-[var(--line-soft)] rounded-[var(--r-lg)] border border-[var(--line-soft)]">
          {totals.map((label, index) => <div key={label} className="min-w-0 px-2 py-2 sm:px-3">
            <dt className="text-[11px] text-[var(--fg-muted)]">{label}</dt>
            <dd className="m-0 text-[13px] font-semibold [word-break:keep-all]">{duration(detail.summary[index], tr)}</dd>
          </div>)}
        </dl>}
      </>}
      <div className="min-w-0">
        <SegmentedControl<Period> variant="tray" size="sm" value={range} aria-label={tr("기간", "Period")}
          onChange={(value) => change("range", value === "24h" ? null : value)}
          options={[{ value: "6h", label: tr("6시간", "6h") }, { value: "24h", label: tr("24시간", "24h") },
            { value: "3d", label: tr("3일", "3d") }, { value: "7d", label: tr("7일", "7d") }]} />
      </div>
      {query.isError && query.data && <SectionErrorRetry message={tr("최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh. Showing the last result.")} retryLabel={tr("다시 시도", "Retry")} onRetry={retry} />}
      <WorkflowRunTimeline
        key={focus || (workspace ? props.ws : props.project.id)}
        className={`project-time ${workspace ? "workspace-time" : focus ? "stage-time" : "item-time"}`}
        runs={rows} maxHeight="none" now={0}
        from={detail ? Math.max(window.from, detail.row.start - padding) : window.from}
        to={detail ? Math.min(to, detail.row.end + padding) : to}
        title={workspace ? tr("지금 움직임", "Activity") : focus ? tr("단계", "Stages") : tr("일감", "Items")}
        loading={query.isPending} error={query.isError && !query.data ? tr("실행 기록을 읽지 못했어요.", "Could not load run history.") : undefined}
        onRetry={retry} onShift={shift} onOpen={focus ? undefined : open}
        labels={{
          states, summary: () => "", empty, duration: (ms) => duration(ms, tr),
          open: workspace ? tr("프로젝트 열기", "Open project") : tr("일감 열기", "Open item"),
          earlier: tr("이전 기간", "Earlier"), later: tr("다음 기간", "Later"), retry: tr("다시 시도", "Retry"),
          loading: tr("실행 기록을 불러오는 중", "Loading run history"), runs: tr("실행 목록", "Runs"), phases: tr("범례", "Legend"),
          kinds: workspace ? { agent: tr("동시에 1개", "1 item"), lookup: tr("2개", "2 items"), record: tr("3개 이상", "3+ items"), wait: tr("도는 일감 없음", "No items running") }
            : { agent: totals[1], lookup: tr("다시 함", "Retry"), action: totals[2], wait: totals[3], approval: states["needs-you"] },
        }}
      />
      {!focus && query.data && inactive > 0 && <Cap>{workspace ? tr(`이 기간에 안 움직인 프로젝트 ${inactive}개`, `${inactive} inactive projects`)
        : tr(`이 기간에 안 움직인 일감 ${inactive}개`, `${inactive} inactive items`)}</Cap>}
    </div>
  );
}
