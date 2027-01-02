import { Inbox } from "lucide-react";
import { useCallback, useMemo } from "react";
import { useSearchParams } from "react-router";
import type { Decision } from "../../api/decisions";
import { formatRelativeTime } from "../../app/shellFormatting";
import { PageFrame } from "../../app/PageFrame";
import { Button } from "../../kit/free/button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { plainLine } from "../../lib/plainLine";
import type { Agent } from "../../types";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import AgentPersona from "../AgentPersona";
import { CardBoundary } from "../common/CardBoundary";
import { Cap, CardNote, CardSkeleton, KitCard, RowButton, RowLink, StatusDot } from "../common/KitPrimitives";
import { NotConnected } from "../common/NotConnected";
import { buildTodoItems } from "../home/homeModel";
import { useWaitingItems } from "../projects/projectQueries";
import { DecisionDrawer } from "./DecisionDrawer";
import { decisionHeading, decisionStatus, isTestDecision, useOpenDecisions, usePastDecisions } from "./decisionModel";

type Tr = (ko: string, en: string) => string;
type View = "open" | "past";

const NONE: readonly Decision[] = [];
const ROW = "border-t border-[var(--line-soft)] first:border-t-0";

function DecisionRow({ decision, agent, selected, onOpen, isKo, tr }: {
  decision: Decision;
  agent?: Agent;
  selected: boolean;
  onOpen: (id: string) => void;
  isKo: boolean;
  tr: Tr;
}) {
  const status = decisionStatus(decision, tr);
  const settled = decision.lifecycle !== "open";
  const at = decision.selection?.selected_at ?? decision.closed_at ?? decision.created_at;
  const detail = [
    settled ? decision.selection?.label ?? (decision.selection ? tr("모두 제외", "None chosen") : status.label) : null,
    formatRelativeTime(Date.parse(at), isKo),
  ].filter(Boolean).join(" · ");
  return (
    <RowButton className={ROW} selected={selected} onClick={() => onOpen(decision.request_id)}>
      <StatusDot tone={status.tone} />
      <span className="min-w-0 flex-1">
        <span className="block text-[13.5px] leading-5 text-[var(--fg)] [overflow-wrap:anywhere]">{decisionHeading(decision)}</span>
        <span className="block text-[13.5px] leading-5 text-[var(--fg-dim)] [overflow-wrap:anywhere]">{plainLine(decision.title)}</span>
        <Cap className="block truncate">{detail}</Cap>
        <span className="sr-only">{status.label}</span>
      </span>
      {agent ? <AgentPersona agent={agent} size={20} /> : null}
    </RowButton>
  );
}

function WaitingTasks({ decisions, isKo, tr }: { decisions: readonly Decision[]; isKo: boolean; tr: Tr }) {
  const waiting = useWaitingItems();
  const items = useMemo(
    () => buildTodoItems({ decisions, waiting: waiting.items, tr, isKo }).filter((item) => item.kind === "attention"),
    [decisions, waiting.items, tr, isKo],
  );
  const title = tr("확인이 필요한 일감", "Project tasks that need attention");
  const stale = waiting.state === "failed"
    ? <Cap>{tr("프로젝트의 최신 상태를 읽지 못해 확인이 필요한 일감이 빠졌을 수 있어요.", "Projects could not be refreshed, so tasks that need attention may be missing.")}</Cap>
    : null;
  if (items.length === 0) return stale;
  return (
    <section aria-label={title} className="grid gap-2">
      <h2 className="m-0 text-xs font-semibold text-[var(--fg-muted)]">{title}</h2>
      {stale}
      <KitCard>
        {items.map((item) => (
          <RowLink key={item.key} to={item.to} className={ROW}>
            <StatusDot tone={item.tone} />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-[13.5px] leading-5 text-[var(--fg)]">{item.title}</span>
              <Cap className="block truncate">{item.detail}</Cap>
            </span>
          </RowLink>
        ))}
      </KitCard>
    </section>
  );
}

export default function DecisionsPage({ isKo, agents }: { isKo: boolean; agents: Agent[] }) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const [params, setParams] = useSearchParams();
  const view: View = params.get("view") === "past" ? "past" : "open";
  const id = params.get("id");
  const open = useOpenDecisions();
  const past = usePastDecisions(view === "past");
  const byId = useMemo(() => new Map(agents.map((agent) => [agent.id, agent])), [agents]);

  const query = view === "past" ? past : open;
  const listed = (view === "past"
    ? past.data?.pages.flatMap((page) => page.decisions).filter((decision) => decision.lifecycle !== "open")
    : open.data?.decisions)?.filter((decision) => !isTestDecision(decision));
  const update = (key: "id" | "view", value: string | null, replace: boolean) => setParams((previous) => {
    const next = new URLSearchParams(previous);
    if (value === null) next.delete(key);
    else next.set(key, value);
    return next;
  }, { replace });

  let body = null;
  if (listed?.length) {
    body = (
      <KitCard>
        {listed.map((decision) => (
          <DecisionRow
            key={decision.request_id}
            decision={decision}
            agent={byId.get(decision.agent_id)}
            selected={decision.request_id === id}
            onOpen={(next) => update("id", next, false)}
            isKo={isKo}
            tr={tr}
          />
        ))}
      </KitCard>
    );
  } else if (listed && view === "past") {
    body = past.hasNextPage ? null : <KitCard><CardNote>{tr("지난 결정이 없어요.", "No past decisions.")}</CardNote></KitCard>;
  } else if (listed) {
    body = (
      <NotConnected icon={Inbox} title={tr("기다리는 결정이 없어요", "Nothing is waiting for you")}>
        {tr("에이전트가 물어볼 일이 생기면 여기와 Discord에 함께 올라와요.", "When an agent needs your answer, it appears here and in Discord.")}
      </NotConnected>
    );
  } else if (!query.isError) {
    body = <KitCard><CardSkeleton label={tr("결정을 불러오는 중", "Loading decisions")} /></KitCard>;
  }

  return (
    <PageFrame
      testId="decisions-page"
      title={tr("결정", "Decisions")}
      description={tr("에이전트가 물어본 일이에요. Discord와 여기 중 한 곳에서만 고르면 돼요.", "What agents asked you. Answer in Discord or here, once.")}
      actions={
        <SegmentedControl<View>
          variant="tray"
          value={view}
          onChange={(next) => update("view", next === "past" ? "past" : null, true)}
          aria-label={tr("결정 보기", "Decision view")}
          options={[
            { value: "open", label: tr("기다리는 결정", "Waiting") },
            { value: "past", label: tr("지난 결정", "Past") },
          ]}
        />
      }
    >
      <div className="grid min-w-0 max-w-3xl gap-6">
        {query.isError ? (
          <SectionErrorRetry
            message={listed ? tr("최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh. Showing what was last read.") : tr("결정을 불러오지 못했어요.", "Could not load decisions.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={() => void query.refetch()}
          />
        ) : null}
        {body}
        {view === "past" && past.hasNextPage ? (
          <Button variant="secondary" size="lg" className="justify-self-start" loading={past.isFetchingNextPage} onClick={() => void past.fetchNextPage()}>
            {tr("더 보기", "Show more")}
          </Button>
        ) : null}
        {view === "open" ? (
          <CardBoundary name={tr("확인이 필요한 일감", "tasks that need attention")} isKo={isKo}>
            <WaitingTasks decisions={open.data?.decisions ?? NONE} isKo={isKo} tr={tr} />
          </CardBoundary>
        ) : null}
      </div>
      <DecisionDrawer
        id={id}
        listed={listed?.find((decision) => decision.request_id === id)}
        isKo={isKo}
        tr={tr}
        onClose={() => update("id", null, true)}
      />
    </PageFrame>
  );
}
