import { ExternalLink } from "lucide-react";
import type { ReactNode } from "react";
import { Link } from "react-router";
import { isMissing, type Project, type ProjectItem } from "../../api/projects";
import { formatRelativeTime } from "../../app/shellFormatting";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { SectionErrorRetry, SectionLoading } from "../agent-manager/AgentInfoCardSections";
import AgentPersona from "../AgentPersona";
import { Cap, Chip, KeyValue, StatusDot, type DotTone } from "../common/KitPrimitives";
import MarkdownContent from "../common/MarkdownContent";
import { decisionPath } from "../decisions/decisionModel";
import { ProjectRunEvidence } from "./ProjectRunEvidence";
import { useProjectItem } from "./projectQueries";
import { itemNumber, itemState, type Tr } from "./projectView";

const HEADING = "m-0 text-[13.5px] leading-5 font-semibold";
const LINK = "inline-flex min-h-11 max-w-full items-center gap-1.5 text-[13px] font-medium text-[var(--accent-fg)] hover:underline sm:min-h-0";

const STAGE_STATES: Record<string, { tone: DotTone; label: [string, string] }> = {
  waiting: { tone: "neutral", label: ["대기", "Waiting"] },
  not_started: { tone: "neutral", label: ["대기", "Waiting"] },
  reserved: { tone: "info", label: ["준비 중", "Preparing"] },
  consumed: { tone: "info", label: ["준비 중", "Preparing"] },
  started: { tone: "info", label: ["진행 중", "Running"] },
  passed: { tone: "ok", label: ["통과", "Passed"] },
  rejected: { tone: "warn", label: ["돌려보냄", "Sent back"] },
  failed: { tone: "err", label: ["실패", "Failed"] },
  errored: { tone: "err", label: ["오류", "Error"] },
  needs_decision: { tone: "warn", label: ["결정 대기", "Awaiting a decision"] },
  skipped: { tone: "neutral", label: ["건너뜀", "Skipped"] },
  cancelled: { tone: "neutral", label: ["취소됨", "Cancelled"] },
  stopped: { tone: "neutral", label: ["멈춤", "Stopped"] },
};

function OutLink({ href, children }: { href: string; children: ReactNode }) {
  return <a href={href} target="_blank" rel="noopener noreferrer" className={LINK}><span className="truncate">{children}</span><ExternalLink size={13} aria-hidden className="shrink-0" /></a>;
}

export function ProjectItemPanel({ project, id, listed, language, tr }: { project: Project; id: string; listed?: ProjectItem; language: string; tr: Tr }) {
  const query = useProjectItem(project.id, id);
  const roster = useWorkspaceAgents();
  const detail = query.data;
  const item = detail && listed && listed.revision > detail.revision ? listed : detail ?? listed;
  const stageName = new Map(project.board?.map((stage) => [stage.id, stage.name]));
  const failure = query.isError ? (
    <SectionErrorRetry
      message={isMissing(query.error) ? tr("이 작업을 찾지 못했어요.", "This task was not found.") : tr("작업 내용을 불러오지 못했어요.", "Could not load the task.")}
      retryLabel={tr("다시 시도", "Retry")}
      onRetry={isMissing(query.error) ? undefined : () => void query.refetch()}
    />
  ) : null;
  if (!item) return failure ?? <SectionLoading label={tr("작업을 불러오는 중", "Loading the task")} />;
  const agent = item.agent && roster?.find((known) => known.id === item.agent?.id);
  const state = itemState(item, tr);
  return (
    <div data-testid="project-item" className="grid min-w-0 gap-5 [overflow-wrap:anywhere]">
      <header className="grid min-w-0 gap-2">
        <span className="font-mono text-xs text-[var(--fg-muted)]">{itemNumber(item)}</span>
        <h2 className="m-0 text-[16px] leading-6 font-semibold [word-break:keep-all]">{item.title}</h2>
        <span className="flex min-w-0 flex-wrap items-center gap-2">
          <Chip>{stageName.get(item.board_stage) ?? item.board_stage}</Chip>
          {state ? <Chip tone={state.tone} dot>{state.text}</Chip> : null}
          {item.labels.map((label) => <Chip key={label}>{label}</Chip>)}
        </span>
      </header>
      {failure}
      {item.waiting ? (
        <section className="grid gap-1.5">
          <h3 className={HEADING}>{tr("확인할 일", "Needs attention")}</h3>
          <p className="m-0 text-[13px] leading-5 text-[var(--fg-dim)]">{item.waiting.text}</p>
          {item.waiting.decision_request_id ? <Link to={decisionPath(item.waiting.decision_request_id)} className={LINK}>{tr("결정 열기", "Open the decision")}</Link> : null}
        </section>
      ) : null}
      <dl className="m-0 grid min-w-0 gap-2">
        {agent ? <KeyValue dl label={tr("담당", "Assignee")}><span className="inline-flex min-w-0 items-center gap-2"><AgentPersona agent={agent} size={20} />{localeName(language, agent)}</span></KeyValue>
          : item.agent ? <KeyValue dl label={tr("담당", "Assignee")}>{item.agent.id}</KeyValue> : null}
        {item.issue ? <KeyValue dl label={tr("이슈", "Issue")}><OutLink href={item.issue.url}>{item.issue.repo}#{item.issue.number}</OutLink></KeyValue> : null}
        {item.pull_request ? <KeyValue dl label="PR"><OutLink href={item.pull_request.url}>#{item.pull_request.number} · {item.pull_request.state}</OutLink></KeyValue> : null}
        {detail?.depends_on.length ? <KeyValue dl label={tr("먼저 끝나야 하는 작업", "Depends on")} valueTitle={detail.depends_on.join(", ")}>{detail.depends_on.join(", ")}</KeyValue> : null}
        <KeyValue dl label={tr("이 단계에 들어온 때", "In this stage since")}>{formatRelativeTime(Date.parse(item.stage_entered_at), language === "ko")}</KeyValue>
      </dl>
      {detail?.stages.length ? (
        <section className="grid min-w-0 gap-1.5">
          <h3 className={HEADING}>{tr("단계", "Stages")}</h3>
          <ol className="m-0 grid list-none gap-1 p-0">
            {detail.stages.map((stage) => {
              const known = typeof stage.state === "string" ? STAGE_STATES[stage.state] : undefined;
              return (
                <ProjectRunEvidence key={JSON.stringify([detail.uid, stage.id, stage.key, stage.run_id])} item={detail} stage={stage} tr={tr}>
                  <StatusDot tone={known?.tone ?? "neutral"} />
                  <span className="min-w-0 flex-1 truncate">{[stageName.get(stage.id) ?? stage.id, stage.key].filter(Boolean).join(" · ")}</span>
                  <Cap className="shrink-0">{[known ? tr(...known.label) : typeof stage.state === "string" ? stage.state : null, stage.attempt > 1 && tr(`${stage.attempt}번째`, `attempt ${stage.attempt}`)].filter(Boolean).join(" · ")}</Cap>
                </ProjectRunEvidence>
              );
            })}
          </ol>
        </section>
      ) : null}
      {detail?.acceptance.length ? (
        <section className="grid min-w-0 gap-1.5">
          <h3 className={HEADING}>{tr("완료 기준", "Done when")}</h3>
          <ul className="m-0 grid list-disc gap-1 pl-4 text-[13px] leading-5 text-[var(--fg-dim)]">{detail.acceptance.map((criterion) => <li key={criterion.id}>{criterion.text}</li>)}</ul>
        </section>
      ) : null}
      {detail?.body.trim() ? (
        <section className="grid min-w-0 gap-1.5">
          <h3 className={HEADING}>{tr("내용", "Description")}</h3>
          <MarkdownContent content={detail.body} allowImages={false} className="min-w-0 text-[13px] leading-5" />
        </section>
      ) : null}
      {!detail && !query.isError ? <SectionLoading label={tr("작업을 불러오는 중", "Loading the task")} /> : null}
    </div>
  );
}
