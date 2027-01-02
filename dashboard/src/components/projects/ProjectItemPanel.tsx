import { ExternalLink } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Link } from "react-router";
import { isMissing, type Project, type ProjectItem, type TaskState } from "../../api/projects";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { formatDurationMs } from "../../lib/formatDuration";
import { plainLine } from "../../lib/plainLine";
import { AgentDetailSection, SectionErrorRetry, SectionLoading } from "../agent-manager/AgentInfoCardSections";
import AgentPersona from "../AgentPersona";
import { DiscordText } from "../common/DiscordText";
import { Cap, cn, StatusDot } from "../common/KitPrimitives";
import { decisionPath } from "../decisions/decisionModel";
import { ItemProgress } from "./ProjectBoard";
import { ProjectRunEvidence, stageThread, Thread } from "./ProjectRunEvidence";
import { useProjectItem } from "./projectQueries";
import { hasStoppedRun, itemNumber, itemState, nextStep, leadLine, pendingText, personWait, projectPath, readableBody, stageName, stageState, type Tr } from "./projectView";
import { useProjectChange } from "./useProjectChange";

const FACTS = "m-0 grid min-w-0 grid-cols-[4rem_minmax(0,1fr)] items-baseline gap-x-3 gap-y-2 text-[13px] leading-5";
const LINK = "text-[var(--accent-fg)] hover:underline pointer-coarse:inline-flex pointer-coarse:min-h-11 pointer-coarse:items-center";
const PULL_STATES: Record<string, [string, string]> = { open: ["열림", "open"], merged: ["반영됨", "merged"], closed: ["닫힘", "closed"] };

function Fact({ label, testId, clamp, children }: { label: string; testId?: string; clamp?: boolean; children: ReactNode }) {
  return <><dt className="text-[var(--fg-muted)]">{label}</dt><dd data-testid={testId} className={cn("m-0 min-w-0", clamp && "line-clamp-3")}>{children}</dd></>;
}

function OutLink({ href, children }: { href: string; children: ReactNode }) {
  return <a href={href} target="_blank" rel="noopener noreferrer" className={LINK}>{children}<ExternalLink size={12} aria-hidden className="ml-1 inline shrink-0" /></a>;
}

export function ProjectItemPanel({
  project,
  id,
  listed,
  today,
  language,
  tr,
  connected = true,
  online = true,
  locked = false,
}: {
  project: Project;
  id: string;
  listed?: ProjectItem;
  today: string;
  language: string;
  tr: Tr;
  connected?: boolean;
  online?: boolean;
  locked?: boolean;
}) {
  const query = useProjectItem(project.id, id);
  const roster = useWorkspaceAgents();
  const [open, setOpen] = useState<Record<string, boolean>>({});
  const { run, busy, message, dialog } = useProjectChange({ project, itemId: id, online, locked, tr });
  const missing = isMissing(query.error);
  const behind = query.data && listed && listed.revision > query.data.revision;
  const detail = missing || behind ? undefined : query.data;
  const item = missing ? undefined : detail ?? listed;
  const failure = query.isError || (behind && !query.isFetching) ? (
    <SectionErrorRetry
      message={missing ? tr("이 일감을 찾지 못했어요.", "This item was not found.") : tr("일감 내용을 불러오지 못했어요.", "Could not load the item.")}
      retryLabel={tr("다시 시도", "Retry")}
      onRetry={missing ? undefined : () => void query.refetch()}
    />
  ) : null;
  if (!item) return failure ?? <SectionLoading label={tr("일감을 불러오는 중", "Loading the item")} />;
  const agent = item.agent && roster?.find((known) => known.id === item.agent?.id);
  const number = itemNumber(item);
  const unread = failure ? tr("불러오지 못했어요", "Could not load") : tr("불러오는 중이에요", "Loading");
  const next = nextStep({ project, item, detail, unread, isKo: language === "ko", tr });
  const waiting = personWait(item);
  const decision = waiting?.decision_request_id;
  const lead = detail && leadLine(detail.body, detail.title);
  const over = item.status === "done" || item.status === "cancelled";
  const stages = detail?.stages.filter((stage) => !over || stage.started) ?? [];
  const nameOf = (id: string) => stageName(project.board, id, tr);
  const threads = over ? [] : stages.flatMap((stage) => {
    const thread = stageThread(stage);
    return thread && (stage.state === "started" || stage.state === "consumed") ? [{ stage, thread }] : [];
  });
  const passed = stages.filter(({ state }) => state === "passed" || state === "skipped").length;
  const controls = project.status !== "archived" ? project.controls : undefined;
  const tasks = controls?.tasks ?? [];
  const task = tasks.find((entry) => entry.id === item.id);
  const canAct = Boolean(controls && task && item.status === "failed");
  const stoppedRun = hasStoppedRun(detail);
  const showRetry = Boolean(task?.retryable || stoppedRun);
  const actionBlocked = locked || busy || Boolean(controls?.edit_denied);
  const actionHint = !connected || !online
    ? { alert: true, text: tr("연결이 끊겼어요. 다시 연결한 뒤 변경할 수 있어요.", "Disconnected. Reconnect to make changes.") }
    : locked
      ? { alert: false, text: tr("최신 상태를 확인하기 전까지 변경을 잠갔어요.", "Changes are locked until the latest state is confirmed.") }
      : controls?.edit_denied
        ? { alert: false, text: tr("세션과 실행이 모두 끝난 뒤 취소하거나 다시 시도할 수 있어요.", "Wait for all sessions and runs to settle before retrying or cancelling.") }
        : task?.retryable
          ? { alert: false, text: tr("재시도 준비 뒤 프로젝트 제어에서 재개를 누르면 다시 시작해요.", "After preparing a retry, resume from Project controls to start again.") }
          : stoppedRun
            ? {
                alert: false,
                text: project.control === "running"
                  ? tr("프로젝트 제어에서 먼저 멈춘 뒤 재시도 준비를 누를 수 있어요.", "Stop the project in Project controls first to unlock Prepare retry.")
                  : tr("프로젝트가 멈춘 뒤 재시도 준비를 누를 수 있어요.", "Prepare retry unlocks once the project stops."),
              }
            : { alert: false, text: tr("취소하면 끝남으로 옮겨지고 확인 필요에서 내려가요.", "Cancelling moves this item to Done and clears Needs attention.") };
  const children = detail?.children.map((child) => {
    const { status, phases } = tasks.find((task) => task.id === child.id) ?? {
      status: child.status,
      phases: [{ stage: nameOf(child.board_stage), kind: child.status === "needs_decision" ? "asking" : child.status, round: 1 }],
    };
    return { ...child, status, phases };
  }) ?? [];
  const counted = children.filter((child) => child.status !== "cancelled");
  const finished = counted.filter((child) => child.status === "done").length;
  const needs = tasks.filter((task) => detail?.depends_on.includes(task.id) && task.status !== "done" && !children.some((child) => child.id === task.id));
  const taskLink = (task: Pick<TaskState, "id" | "title" | "status" | "phases">, number?: number | null) => (
    <Link key={task.id} to={projectPath(project.id, task.id)} className={LINK}>
      {[[number && `#${number}`, plainLine(task.title)].filter(Boolean).join(" "), itemState(task, tr).text].join(" · ")}
    </Link>
  );
  const body = detail && readableBody(detail.body);
  const fold = (key: string) => ({ foldable: true, open: Boolean(open[key]), onToggle: () => setOpen((shown) => ({ ...shown, [key]: !shown[key] })) });
  return (
    <div data-testid="project-item" className="grid min-w-0 gap-4 [overflow-wrap:anywhere]">
      <header className="grid min-w-0 gap-1.5">
        {number ? <span className="font-mono text-xs text-[var(--fg-muted)]">{number}</span> : null}
        <h2 data-testid="item-title" className="m-0 text-[16px] leading-6 font-semibold [word-break:keep-all]">{plainLine(item.title)}</h2>
        {lead ? <p className="m-0 line-clamp-3 text-[13px] leading-5 text-[var(--fg-dim)]">{lead}</p> : null}
      </header>
      <dl className={FACTS}>
        <Fact label={tr("지금", "Now")} testId="item-now">
          <div className="flex min-w-0 flex-wrap items-start gap-x-3 gap-y-1">
            <ItemProgress item={item} today={today} tr={tr} isKo={language === "ko"} />
            {threads.map(({ stage, thread }) => (
              <Thread key={thread} id={thread} tr={tr} name={threads.length > 1 ? [nameOf(stage.id), stage.key].filter(Boolean).join(" · ") : undefined} />
            ))}
          </div>
        </Fact>
        <Fact label={tr("다음", "Next")} testId="item-next">
          {next}{decision ? <> · <Link to={decisionPath(decision)} className={LINK}>{tr("결정 열기", "Open the decision")}</Link></> : null}
        </Fact>
        {waiting || item.pending ? (
          <Fact label={decision ? tr("물음", "Question") : tr("이유", "Reason")} testId="item-why" clamp={Boolean(decision)}>{plainLine(waiting?.text ?? pendingText(item.pending!, tr))}</Fact>
        ) : null}
      </dl>
      {canAct && task ? (
        <div data-testid="item-actions" className="grid min-w-0 gap-2 rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-2)] p-3">
          <div className="flex flex-wrap items-center gap-2">
            <Button size="sm" variant="destructive" disabled={actionBlocked} onClick={() => run({ kind: "cancel", task })}>
              {tr("일감 취소", "Cancel item")}
            </Button>
            {showRetry ? (
              <Button size="sm" variant="secondary" disabled={actionBlocked || !task.retryable} onClick={() => run({ kind: "reopen", task })}>
                {tr("재시도 준비", "Prepare retry")}
              </Button>
            ) : null}
          </div>
          <p role={actionHint.alert ? "alert" : undefined} className="m-0 text-[12.5px] leading-5 text-[var(--fg-muted)]">{actionHint.text}</p>
        </div>
      ) : null}
      {message ? <p role="status" className="m-0 text-[13px] leading-5 text-[var(--fg-dim)]">{message}</p> : null}
      {dialog}
      <dl className={FACTS}>
        {agent ? <Fact label={tr("담당", "Assignee")}><span className="inline-flex min-w-0 items-center gap-2"><AgentPersona agent={agent} size={20} />{localeName(language, agent)}</span></Fact> : null}
        {needs.length ? (
          <Fact label={tr("앞선 일감", "Waits for")}>
            <span className="grid gap-1">{needs.map((task) => taskLink(task, task.number))}</span>
          </Fact>
        ) : null}
        {children.length ? (
          <Fact label={tr("나눈 일감", "Split into")} testId="item-children">
            <span className="grid gap-1">
              <span>{tr(`${counted.length}개 중 ${finished}개 끝남`, `${finished} of ${counted.length} done`)}</span>
              {children.map((child) => taskLink(child))}
            </span>
          </Fact>
        ) : null}
        {item.issue ? <Fact label={tr("이슈", "Issue")}><OutLink href={item.issue.url}>#{item.issue.number}</OutLink></Fact> : null}
        {item.pull_request ? (
          <Fact label="PR"><OutLink href={item.pull_request.url}>#{item.pull_request.number}{PULL_STATES[item.pull_request.state] ? ` · ${tr(...PULL_STATES[item.pull_request.state])}` : ""}</OutLink></Fact>
        ) : null}
      </dl>
      {failure}
      <div className="grid min-w-0">
        {stages.length ? (
          <AgentDetailSection title={tr("단계", "Stages")} summary={`${passed}/${stages.length}`} fold={fold("stages")}>
            <ol className="m-0 grid list-none gap-1 p-0">
              {stages.map((stage) => {
                const { tone, text } = stageState(stage, item, tr);
                return (
                  <ProjectRunEvidence key={JSON.stringify([detail!.uid, stage.id, stage.key, stage.run_id])} item={detail!} stage={stage} tr={tr}>
                    <StatusDot tone={tone} />
                    <span className="min-w-0 flex-1">{[nameOf(stage.id), stage.key].filter(Boolean).join(" · ")}</span>
                    <Cap className="shrink-0">{[text, stage.duration_ms != null && formatDurationMs(stage.duration_ms, language === "ko")].filter(Boolean).join(" · ")}</Cap>
                  </ProjectRunEvidence>
                );
              })}
            </ol>
          </AgentDetailSection>
        ) : null}
        {detail?.acceptance.length ? (
          <AgentDetailSection title={tr("완료 기준", "Done when")} summary={detail.acceptance.length} fold={fold("acceptance")}>
            <ul className="m-0 grid list-disc gap-1 pl-4 text-[13px] leading-5 text-[var(--fg-dim)]">{detail.acceptance.map((criterion) => <li key={criterion.id}><DiscordText>{criterion.text}</DiscordText></li>)}</ul>
          </AgentDetailSection>
        ) : null}
        {body ? (
          <AgentDetailSection title={tr("이슈 본문", "Issue text")} fold={fold("body")}>
            <DiscordText className="min-w-0 text-[13px] leading-5">{body}</DiscordText>
          </AgentDetailSection>
        ) : null}
      </div>
    </div>
  );
}
