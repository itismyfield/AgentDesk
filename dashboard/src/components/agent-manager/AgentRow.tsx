import { ChevronRight } from "lucide-react";
import type { KeyboardEvent } from "react";
import type { Agent } from "../../types";
import { localeName } from "../../i18n";
import { getProviderMeta } from "../../app/providerTheme";
import AgentPersona, { type PersonaState } from "../AgentPersona";
import { RowButton, StatusDot, type DotTone } from "../common/KitPrimitives";
import { agentStateLabel, type HomeAgent, type HomeAgentState } from "../home/homeModel";
import type { Translator } from "./types";

export function agentStatusLabel(status: Agent["status"], tr: Translator): string {
  if (status === "working") return tr("작업 중", "Working");
  if (status === "offline") return tr("오프라인", "Offline");
  if (status === "break") return tr("휴식", "Break");
  return tr("대기", "Idle");
}

const STATUS_TONE: Record<Agent["status"], DotTone> = { working: "info", idle: "neutral", break: "warn", offline: "err" };
const STATE_TONE: Record<HomeAgentState, DotTone> = { working: "info", background: "warn", resting: "neutral", noSession: "neutral", unknown: "neutral" };

export function AgentStatusBadge({ status, state, tr }: { status: Agent["status"]; state?: HomeAgentState; tr: Translator }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <StatusDot tone={state ? STATE_TONE[state] : STATUS_TONE[status] ?? "neutral"} />
      {state ? agentStateLabel(state, tr) : agentStatusLabel(status, tr)}
    </span>
  );
}

export function agentSecondaryLine(agent: Agent, locale: string): string | null {
  const primary = localeName(locale, agent);
  const real = localeName(locale, { ...agent, alias: null });
  if (real !== primary) return real;
  const other = locale === "en" ? agent.name_ko || agent.name : agent.name;
  return other && other !== primary ? other : null;
}

export const PERSONA: Record<HomeAgentState, PersonaState> = { working: "working", background: "waiting", resting: "idle", noSession: "idle", unknown: "offline" };

interface AgentRowProps {
  entry: HomeAgent;
  line: string;
  warn: boolean;
  locale: string;
  tr: Translator;
  selected: boolean;
  onSelect: () => void;
  onKeyDown?: (event: KeyboardEvent<HTMLButtonElement>) => void;
}

export default function AgentRow({ entry, line, warn, locale, tr, selected, onSelect, onKeyDown }: AgentRowProps) {
  const { agent } = entry;
  const name = localeName(locale, agent);
  const secondary = agentSecondaryLine(agent, locale);
  const provider = getProviderMeta(agent.cli_provider).label;
  const checkLabel = tr("설정 확인 필요", "Settings to check");
  return (
    <RowButton
      data-testid={`agents-row-${agent.id}`}
      data-agent-item={agent.id}
      selected={selected}
      onClick={onSelect}
      onKeyDown={onKeyDown}
      className="min-h-12 py-2"
    >
      <span aria-hidden className="flex"><AgentPersona agent={agent} state={PERSONA[entry.state]} size={28} /></span>
      <span className="min-w-0 flex-1 @2xl:flex-none @2xl:basis-44">
        <span className="block truncate leading-5 font-medium text-[var(--fg)]" title={name}>{name}</span>
        <span className="block truncate text-xs leading-4 text-[var(--fg-muted)] @2xl:hidden" title={line}>{line}</span>
        {secondary ? <span className="hidden truncate text-xs leading-4 text-[var(--fg-muted)] @2xl:block">{secondary}</span> : null}
      </span>
      <span className="hidden min-w-0 flex-1 truncate text-[var(--fg-dim)] @2xl:block" title={line}>{line}</span>
      {warn ? (
        <span className="flex shrink-0 items-center gap-1.5 text-xs text-[var(--fg-dim)]" title={checkLabel}>
          <StatusDot tone="warn" />
          <span className="sr-only">{checkLabel}</span>
          <span aria-hidden className="@max-lg:hidden">{checkLabel}</span>
        </span>
      ) : null}
      <span className="hidden w-20 shrink-0 text-right text-xs whitespace-nowrap text-[var(--fg-dim)] @lg:block">{provider}</span>
      <span className="hidden w-20 shrink-0 text-right text-xs whitespace-nowrap text-[var(--fg-muted)] tabular-nums @xl:block">
        {tr(`완료 ${agent.stats_tasks_done.toLocaleString()}`, `${agent.stats_tasks_done.toLocaleString()} done`)}
      </span>
      <ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
    </RowButton>
  );
}
