import { useMemo, useRef, type KeyboardEvent } from "react";
import { Pencil, Plus, Search, UsersRound } from "lucide-react";
import { formatElapsedCompact } from "../../agent-insights";
import type { Agent, DispatchedSession } from "../../types";
import { localeName } from "../../i18n";
import { isTestAgent } from "../../lib/agentHelpers";
import { Button } from "../../kit/free/button-clean";
import { Checkbox } from "../../kit/free/checkbox-clean";
import { EmptyState } from "../../kit/free/empty-state-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { Select } from "../../kit/free/select-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { ActionMenu } from "../common/ActionMenu";
import { KitCard } from "../common/KitPrimitives";
import { AGENT_STATES, agentLine, agentStateLabel, monitorView, type HomeAgent } from "../home/homeModel";
import { useAgentTurns } from "../home/useHomeData";
import AgentInfoCard from "./AgentInfoCard";
import AgentRow from "./AgentRow";
import { AgentsAttentionCard, useAgentsAttention } from "./AgentsAttentionCard";
import { AgentsUnlinkedSessions } from "./AgentsUnlinkedSessions";
import { filterAgents, isListedAgent, isStandIn, type AgentStatusFilter } from "./agent-list-controls";
import type { Translator } from "./types";
import type { AgentSortMode } from "./useAgentManagerController";
import { useAgentDetailShared } from "./useAgentDetailData";
import { AgentManagerStyles } from "./AgentManagerStyles";
import { useWorkspaceAgentsRetry } from "../../contexts/WorkspaceContext";
import { SectionErrorRetry } from "./AgentInfoCardSections";

interface AgentsTabProps {
  tr: Translator;
  locale: string;
  isKo: boolean;
  entries: HomeAgent[];
  sortedEntries: HomeAgent[];
  search: string;
  setSearch: (next: string) => void;
  statusFilter: AgentStatusFilter;
  setStatusFilter: (next: AgentStatusFilter) => void;
  sortMode: AgentSortMode;
  setSortMode: (next: AgentSortMode) => void;
  includeTests: boolean;
  setIncludeTests: (next: boolean) => void;
  selectedAgentId: string | null;
  onSelectAgent: (agentId: string | null) => void;
  unlinkedSessions?: DispatchedSession[];
  onCreateAgent: () => void;
  onEditAgent: (agent: Agent) => void;
  onDuplicateAgent: (agent: Agent) => void;
  onDeleteAgent: (agentId: string) => void;
  onAgentUpdated: () => void;
  onSessionsChange?: () => void;
  saving: boolean;
}

const LIST_PANEL_ID = "agents-list-panel";

export default function AgentsTab({
  tr,
  locale,
  isKo,
  entries,
  sortedEntries,
  search,
  setSearch,
  statusFilter,
  setStatusFilter,
  sortMode,
  setSortMode,
  includeTests,
  setIncludeTests,
  selectedAgentId,
  onSelectAgent,
  unlinkedSessions = [],
  onCreateAgent,
  onEditAgent,
  onDuplicateAgent,
  onDeleteAgent,
  onAgentUpdated,
  onSessionsChange,
  saving,
}: AgentsTabProps) {
  const isMobile = useIsMobile();
  const retry = useWorkspaceAgentsRetry();
  const listRef = useRef<HTMLUListElement>(null);
  const listed = useMemo(() => entries.filter((entry) => isListedAgent(entry.agent, includeTests) && !isStandIn(entry.agent)), [entries, includeTests]);
  const listedAgents = useMemo(() => listed.map((entry) => entry.agent), [listed]);
  const testAgentCount = entries.filter((entry) => isTestAgent(entry.agent)).length;
  const attention = useAgentsAttention(listedAgents, tr);
  const routesKey = useMemo(() => entries.filter((entry) => !isStandIn(entry.agent)).map(({ agent }) =>
    [agent.id, agent.discord_channel_id, agent.discord_channel_alt, agent.discord_channel_cc, agent.discord_channel_cdx].join(":")).sort().join("|"), [entries]);
  const shared = useAgentDetailShared(true, selectedAgentId !== null, routesKey);
  const bound = useMemo(() => (shared.bindings ? new Set(shared.bindings.map((binding) => binding.agentId)) : null), [shared.bindings]);
  const turns = useAgentTurns(isMobile ? [] : listed.filter((entry) => entry.state === "working").map((entry) => entry.agent.id));

  const statusCounts = useMemo(() => {
    const base = filterAgents(entries, { statusFilter: "all", search, includeTests });
    const counts: Record<string, number> = { all: base.length };
    for (const { state } of base) counts[state] = (counts[state] ?? 0) + 1;
    return counts;
  }, [entries, includeTests, search]);
  const statusKeys: AgentStatusFilter[] = ["all", ...AGENT_STATES.filter((state) => state !== "unknown" || Boolean(statusCounts.unknown) || state === statusFilter)];

  const selectedEntry = entries.find((entry) => entry.agent.id === selectedAgentId);
  const selected = selectedEntry?.agent ?? null;
  const reasons = attention.entries.find((entry) => entry.agent.id === selectedAgentId)?.reasons ?? [];
  const filtersActive = search.trim() !== "" || statusFilter !== "all";

  const lineOf = (entry: HomeAgent) => {
    const view = monitorView(turns.get(entry.agent.id), entry, tr);
    if (!view) return agentLine(entry, tr, isKo);
    const elapsed = view.started === null ? "" : ` ${formatElapsedCompact(Date.now() - view.started, isKo)}`;
    return `${agentStateLabel(entry.state, tr)}${elapsed} · ${view.label}`;
  };
  const needsCheck = (agent: Agent) => bound !== null && !bound.has(agent.id);

  const onRowKey = (event: KeyboardEvent<HTMLButtonElement>) => {
    const step = { ArrowDown: 1, ArrowUp: -1, Home: -Infinity, End: Infinity }[event.key];
    if (step === undefined || event.altKey || event.metaKey || event.ctrlKey) return;
    event.preventDefault();
    const rows = Array.from(listRef.current?.querySelectorAll<HTMLButtonElement>("[data-agent-item]") ?? []);
    const index = Math.max(0, Math.min(rows.length - 1, rows.indexOf(event.currentTarget) + step));
    rows[index]?.focus();
    rows[index]?.scrollIntoView?.({ block: "nearest" });
  };

  const detailActions = (agent: Agent) => {
    const name = localeName(locale, agent);
    return (
      <>
        <Button variant="secondary" size="lg" className="min-h-11!" icon={<Pencil size={14} aria-hidden />} onClick={() => onEditAgent(agent)}>
          {tr("편집", "Edit")}
        </Button>
        <ActionMenu
          label={tr(`${name} 메뉴`, `${name} menu`)}
          items={[
            { key: "duplicate", label: tr("복제", "Duplicate"), onSelect: () => onDuplicateAgent(agent) },
            {
              key: "delete",
              label: tr("삭제", "Delete"),
              danger: true,
              disabled: saving || agent.status === "working",
              onSelect: () => onDeleteAgent(agent.id),
              confirm: {
                title: tr(`${name}을(를) 삭제할까요?`, `Delete ${name}?`),
                description: tr("에이전트 설정이 지워지고 되돌릴 수 없어요.", "The agent's settings are removed for good."),
                confirmLabel: tr("삭제", "Delete"),
                cancelLabel: tr("취소", "Cancel"),
              },
            },
          ]}
        />
      </>
    );
  };

  const list =
    retry ? (
      <SectionErrorRetry message={tr("에이전트 목록을 불러오지 못했어요", "Could not load agents")} retryLabel={tr("다시 시도", "Try again")} onRetry={retry} />
    ) : listed.length === 0 ? (
      <EmptyState
        bare
        icon={<UsersRound size={18} />}
        title={tr("아직 에이전트가 없어요", "No agents yet")}
        text={tr("에이전트를 추가하면 여기에서 상태와 설정을 볼 수 있어요.", "Add an agent to see its status and settings here.")}
        action={
          <Button variant="secondary" size="sm" icon={<Plus size={14} aria-hidden />} onClick={onCreateAgent}>
            {tr("에이전트 추가", "Add agent")}
          </Button>
        }
      />
    ) : sortedEntries.length === 0 ? (
      <EmptyState
        bare
        icon={<Search size={18} />}
        title={tr("검색 결과 없음", "No agents found")}
        text={tr("검색어나 상태 조건을 바꿔 보세요.", "Try another search or status.")}
        action={
          filtersActive ? (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => {
                setSearch("");
                setStatusFilter("all");
              }}
            >
              {tr("조건 지우기", "Clear filters")}
            </Button>
          ) : undefined
        }
      />
    ) : (
      <ul ref={listRef} data-testid="agents-list" className="@container m-0 min-w-0 list-none p-0">
        {sortedEntries.map((entry) => (
          <li key={entry.agent.id} className="border-t border-(--line-soft) first:border-t-0">
            <AgentRow
              entry={entry}
              line={lineOf(entry)}
              warn={needsCheck(entry.agent)}
              locale={locale}
              tr={tr}
              selected={entry.agent.id === selectedAgentId}
              onSelect={() => onSelectAgent(entry.agent.id)}
              onKeyDown={onRowKey}
            />
          </li>
        ))}
      </ul>
    );

  return (
    <div data-testid="agents-tab" className="agent-kit-scope grid min-w-0 gap-3 sm:gap-4">
      <AgentManagerStyles />
      <div className="flex min-w-0 flex-wrap items-center gap-2">
        <div className="min-w-0 basis-full sm:w-[34rem] sm:max-w-full sm:basis-auto">
          <SegmentedControl
            kind="tabs"
            variant="tray"
            size="sm"
            className="max-sm:[--aui-segmented-control-clean-px:6px]! max-sm:[--aui-segmented-control-clean-fs:12px]!"
            aria-label={tr("에이전트 상태", "Agent status")}
            value={statusFilter}
            onChange={(value) => setStatusFilter(value as AgentStatusFilter)}
            options={statusKeys.map((key) => ({
              value: key,
              label: key === "all" ? tr("전체", "All") : isMobile && isKo && key === "background" ? "대기" : agentStateLabel(key, tr),
              count: retry ? undefined : statusCounts[key] ?? 0,
              controls: LIST_PANEL_ID,
            }))}
          />
        </div>
        <div className="min-w-0 flex-[1_1_9rem] sm:ml-auto sm:w-56 sm:flex-none">
          <TextField
            type="search"
            size="sm"
            aria-label={tr("에이전트 검색", "Search agents")}
            placeholder={tr("이름·역할 검색", "Search name or role")}
            prefix={<Search size={14} aria-hidden />}
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            clearable
            onClear={() => setSearch("")}
          />
        </div>
        {isMobile ? null : (
          <div className="w-32 shrink-0">
            <Select
              size="sm"
              aria-label={tr("에이전트 정렬", "Sort agents")}
              value={sortMode}
              onChange={(value) => setSortMode(value as AgentSortMode)}
              options={[
                { value: "status", label: tr("상태순", "By status") },
                { value: "name", label: tr("이름순", "By name") },
                { value: "activity", label: tr("활동량순", "By activity") },
                { value: "created", label: tr("생성일순", "By created date") },
              ]}
            />
          </div>
        )}
        {testAgentCount > 0 ? (
          <Checkbox
            data-testid="agents-include-tests"
            checked={includeTests}
            onChange={(event) => setIncludeTests(event.target.checked)}
            label={tr(`테스트 ${testAgentCount}`, `Tests ${testAgentCount}`)}
          />
        ) : null}
      </div>
      {filtersActive ? null : <AgentsAttentionCard attention={attention} locale={locale} tr={tr} onOpenAgent={onSelectAgent} />}
      <KitCard
        id={LIST_PANEL_ID}
        role="tabpanel"
        aria-label={statusFilter === "all" ? tr("모든 에이전트", "All agents") : agentStateLabel(statusFilter, tr)}
        data-testid="agents-roster"
      >
        {list}
      </KitCard>
      <AgentsUnlinkedSessions sessions={unlinkedSessions} locale={locale} tr={tr} isKo={isKo} onSessionsChange={onSessionsChange} />

      {selected ? (
        <AgentInfoCard
          agent={selected}
          state={selectedEntry?.state}
          isKo={isKo}
          locale={locale}
          tr={tr}
          onClose={() => onSelectAgent(null)}
          onAgentUpdated={onAgentUpdated}
          backLabel={tr("목록으로", "Back to list")}
          actions={detailActions(selected)}
          shared={shared}
          turns={isMobile ? undefined : turns}
          reasons={reasons}
        />
      ) : null}
    </div>
  );
}
