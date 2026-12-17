import { ChevronRight } from "lucide-react";
import { useMemo } from "react";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import type { Agent } from "../../types";
import AgentPersona from "../AgentPersona";
import { Cap, Chip, Row, RowButton, SectionCard } from "../common/KitPrimitives";
import type { Tr } from "../home/homeModel";
import { useAgentTurns } from "../home/useHomeData";
import { buildAttention, type AttentionEntry } from "./agentsAttention";

export interface AgentsAttention {
  entries: AttentionEntry[];
}

export function useAgentsAttention(agents: Agent[], tr: Tr): AgentsAttention {
  const workingIds = useMemo(
    () => agents.filter((agent) => agent.status === "working" && !agent.id.startsWith("dispatched:")).map((agent) => agent.id),
    [agents],
  );
  const turns = useAgentTurns(workingIds);
  const entries = useMemo(() => {
    return buildAttention({ agents, turns, tr });
  }, [agents, turns, tr]);
  return { entries };
}

export function AgentsAttentionCard({ attention, locale, isMobile, tr, onOpenAgent }: {
  attention: AgentsAttention;
  locale: string;
  isMobile: boolean;
  tr: Tr;
  onOpenAgent: (agentId: string) => void;
}) {
  const { entries } = attention;
  if (!entries.length) return null;
  return (
    <SectionCard
      title={tr("살펴볼 것", "Needs a look")}
      count={entries.length}
      countTone="warn"
      testId="agents-attention"
    >
      <ul className="m-0 list-none border-t border-[var(--line-soft)] p-0">
        {entries.map(({ agent, reasons }) => {
          const [first] = reasons;
          const more = reasons.length - 1;
          const open = () => onOpenAgent(agent.id);
          const body = (
            <>
              <span aria-hidden className="flex"><AgentPersona agent={agent} size={32} /></span>
              <span className="min-w-0 flex-1">
                <span className="flex min-w-0 items-center gap-2">
                  <span className="truncate text-sm leading-5 font-medium">{localeName(locale, agent)}</span>
                  <Chip tone={first.tone}>{first.chip}</Chip>
                </span>
                <Cap className="mt-0.5 block truncate" title={first.detail}>
                  {more > 0 ? tr(`${first.detail} 외 ${more}건`, `${first.detail} +${more} more`) : first.detail}
                </Cap>
              </span>
            </>
          );
          return (
            <li key={agent.id} className="flex min-w-0 items-center border-t border-[var(--line-soft)] first:border-t-0">
              {isMobile ? (
                <RowButton className="min-h-14" onClick={open}>{body}<ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-muted)]" /></RowButton>
              ) : (
                <>
                  <Row divider={false} className="min-h-14 flex-1">{body}</Row>
                  <span className="shrink-0 pr-4">
                    <Button size="lg" variant="secondary" onClick={open}>{tr("상세", "Details")}</Button>
                  </span>
                </>
              )}
            </li>
          );
        })}
      </ul>
    </SectionCard>
  );
}
