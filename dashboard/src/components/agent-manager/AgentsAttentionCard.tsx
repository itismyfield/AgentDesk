import { ChevronRight } from "lucide-react";
import { useMemo } from "react";
import { localeName } from "../../i18n";
import type { Agent } from "../../types";
import AgentPersona from "../AgentPersona";
import { Cap, Chip, RowButton, SectionCard } from "../common/KitPrimitives";
import { isStuckSuspect, type Tr } from "../home/homeModel";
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

export function AgentsAttentionCard({ attention, locale, tr, onOpenAgent }: {
  attention: AgentsAttention;
  locale: string;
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
          return (
            <li key={agent.id} className="border-t border-[var(--line-soft)] first:border-t-0">
              <RowButton className="py-2.5" onClick={() => onOpenAgent(agent.id)}>
                <span aria-hidden className="flex"><AgentPersona agent={agent} state={isStuckSuspect(agent) ? "stuck" : undefined} size={28} /></span>
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-medium text-[var(--fg)]">{localeName(locale, agent)}</span>
                  <Cap className="block truncate" title={first.detail}>
                    {more > 0 ? tr(`${first.detail} 외 ${more}건`, `${first.detail} +${more} more`) : first.detail}
                  </Cap>
                </span>
                <Chip tone={first.tone}>{first.chip}</Chip>
                <ChevronRight size={16} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
              </RowButton>
            </li>
          );
        })}
      </ul>
    </SectionCard>
  );
}
