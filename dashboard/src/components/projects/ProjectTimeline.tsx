import { useQuery } from "@tanstack/react-query";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { Link, useSearchParams } from "react-router";
import { projectTimeline, type Project } from "../../api/projects";
import { IconButton } from "../../kit/free/icon-button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardSkeleton, KitCard, StatusDot } from "../common/KitPrimitives";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { timelineKey } from "./projectQueries";
import { PROJECTS_PATH, pendingText, projectPath, timelineSearch, type Tr } from "./projectView";
import { ROW_TONE, TimelineChart } from "./TimelineChart";
import { duration, itemTimeline, periods, projectRows, projectSummary, stageMinutes, stateText, usualTimes, workspaceRows, type Period, type RunState } from "./timeline";

export function TimelinePath({ project, tr }: { project: Project; tr: Tr }) {
  const [params] = useSearchParams();
  const phone = useIsMobile();
  const focus = params.get("focus");
  const up = `${PROJECTS_PATH}?${timelineSearch(params, { ws: project.workspace_id })}`;
  const parent = `${PROJECTS_PATH}?${timelineSearch(params, { id: project.id })}`;
  const projects = tr("프로젝트", "Projects");
  return (
    <nav aria-label={tr("현재 위치", "Breadcrumb")} className="flex min-w-0 flex-wrap items-center gap-1.5 text-[13px] text-[var(--fg-muted)] [overflow-wrap:anywhere]">
      <ol className="m-0 flex min-w-0 list-none flex-wrap items-center gap-1.5 p-0">
        {phone ? <li><Link className="flex min-h-11 items-center gap-1" to={focus ? parent : up}>
          <ChevronLeft size={16} aria-hidden className="shrink-0" />{focus ? project.name : projects}
        </Link></li> : <>
          <li><Link className="text-[var(--accent-fg)]" to={up}>{projects}</Link></li><li aria-hidden><ChevronRight size={14} /></li>
          {focus && <><li><Link className="text-[var(--accent-fg)]" to={parent}>{project.name}</Link></li><li aria-hidden><ChevronRight size={14} /></li></>}
        </>}
        <li aria-current="page" className={phone ? "sr-only" : undefined}>{focus ? focus.replace(/^issue-(\d+)$/, "#$1") : project.name}</li>
      </ol>
    </nav>
  );
}

const STATES: RunState[] = ["needs-you", "failed", "running", "scheduled", "stopped", "done"];
const stamp = (time: number) => {
  const at = new Date(time);
  return `${at.getMonth() + 1}/${at.getDate()} ${at.getHours()}:${String(at.getMinutes()).padStart(2, "0")}`;
};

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
  const now = Date.now();
  const end = Date.parse(params.get("end") ?? "");
  const past = end > 0 && end < now ? end : null;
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
  const to = query.data?.to ?? past ?? now;
  const window = { from: to - span, to };
  const items = query.data?.items ?? [];
  const item = focus ? items.find((it) => it.id === focus) : undefined;
  const usual = usualTimes(items);
  const reasons = new Map(workspace || past ? [] : props.project.controls?.tasks.map(({ id, pending }) => [id, pending ? pendingText(pending, tr) : undefined]));
  const read = (it: (typeof items)[number]) => itemTimeline(it, window, tr, usual, reasons.get(it.id));
  const detail = item && read(item);
  const rows = workspace ? workspaceRows(props.projects, items, window, tr, !past) : focus ? detail?.stages ?? []
    : projectRows(items.flatMap((it) => read(it) ?? []));
  const summary = !workspace && !focus && query.data ? projectSummary(items, window, props.project.board) : null;
  const inactive = (workspace ? props.projects.length : items.length) - rows.length;
  const first = Math.min(...rows.map(({ start }) => start));
  const margin = Math.max(60_000, (to - first) * 0.02);
  const shown = rows.length ? { from: Math.max(window.from, first - margin), to: detail ? Math.min(to, detail.row.end + margin) : to } : window;
  const counts = new Map<RunState, number>();
  for (const { state } of rows) counts.set(state, (counts.get(state) ?? 0) + 1);
  const slow = rows.filter((row) => row.usual).length;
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
          {state && <><StatusDot tone={ROW_TONE[state]} />{stateText(state, tr)}</>}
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
      {summary && <details className="rounded-[var(--r-lg)] border border-[var(--line-soft)] text-[13px]">
        <summary className="cursor-pointer px-3 py-3 font-semibold">
          {tr(`기간 요약 · 완료한 일감 ${summary.completed}개`, `Period summary · Items completed: ${summary.completed}`)}
        </summary>
        <div className="grid gap-2 px-3 pb-3">
          <p className="m-0 text-[12px] text-[var(--fg-muted)]">
            {summary.stages.length
              ? tr("같은 단계에서 겹친 실행 시간은 한 번만 더해요.", "Overlapping runs within each stage count once.")
              : tr("이 기간에 실행된 단계가 없어요.", "No stages ran in this period.")}
          </p>
          <ol className="m-0 grid list-none gap-2 p-0">
            {summary.stages.map(({ id, name, ms }) => <li key={id} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-1 sm:grid-cols-[minmax(0,24%)_1fr_8em]">
              <span>{name}</span>
              <span className="text-right font-semibold tabular-nums sm:col-start-3">{stageMinutes(ms, tr)}</span>
              <div className="col-span-2 h-1 rounded-full bg-[var(--line-soft)] sm:col-span-1 sm:col-start-2 sm:row-start-1" aria-hidden>
                <div className="h-full rounded-full bg-[var(--accent-fg)]" style={{ width: `${100 * ms / summary.stages[0].ms}%` }} />
              </div>
            </li>)}
          </ol>
        </div>
      </details>}
      {query.isPending ? <KitCard><CardSkeleton label={tr("실행 기록을 불러오는 중", "Loading run history")} /></KitCard>
        : !query.data ? <KitCard pad="md"><SectionErrorRetry message={tr("실행 기록을 읽지 못했어요.", "Could not load run history.")} retryLabel={tr("다시 시도", "Retry")} onRetry={retry} /></KitCard>
        : <TimelineChart
          key={focus || (workspace ? props.ws : props.project.id)}
          rows={rows} window={shown} load={workspace} tr={tr}
          title={workspace ? tr("지금 움직임", "Activity") : focus ? tr("단계", "Stages") : tr("일감", "Items")}
          openLabel={tr("일감 열기", "Open item")} onOpen={focus ? undefined : open}
          legend={workspace ? { agent: tr("동시에 1개", "1 item"), two: tr("2개", "2 items"), many: tr("3개 이상", "3+ items"), wait: tr("도는 일감 없음", "No items running") }
            : { agent: totals[1], retry: tr("다시 함", "Retry"), check: totals[2], approval: stateText("needs-you", tr), wait: totals[3] }}
          head={<>
            {rows.length ? <span>{STATES.flatMap((name) => counts.get(name) ? `${stateText(name, tr)} ${counts.get(name)}` : []).join(" · ")}</span> : <span className="text-[var(--fg-muted)]">{empty}</span>}
            {slow > 0 && <span className="text-[var(--warn)]">{tr(`보통보다 오래 걸리는 단계 ${slow}개`, `${slow} stages running long`)}</span>}
            <span className="ml-auto flex min-w-0 flex-wrap items-center gap-1 text-xs text-[var(--fg-muted)] tabular-nums">
              <IconButton size="sm" icon={<ChevronLeft size={15} />} label={tr("이전 기간", "Earlier")} onClick={() => shift(-1)} />
              <time dateTime={new Date(shown.from).toISOString()}>{stamp(shown.from)}</time> – <time dateTime={new Date(shown.to).toISOString()}>{stamp(shown.to)}</time>
              <IconButton size="sm" icon={<ChevronRight size={15} />} label={tr("다음 기간", "Later")} onClick={() => shift(1)} />
            </span>
          </>}
        />}
      {!focus && query.data && inactive > 0 && <Cap>{workspace ? tr(`이 기간에 안 움직인 프로젝트 ${inactive}개`, `${inactive} inactive projects`)
        : tr(`이 기간에 안 움직인 일감 ${inactive}개`, `${inactive} inactive items`)}</Cap>}
    </div>
  );
}
