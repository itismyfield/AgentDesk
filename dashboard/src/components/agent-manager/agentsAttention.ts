import type { Agent } from "../../types";
import { detectTurnLoop, formatLoopSummary, stepsFromLiveTurnEvents } from "../../lib/agentObservability";
import type { HomeTone, HomeTurn, Tr } from "../home/homeModel";

export interface AttentionReason {
  key: string;
  tone: HomeTone;
  chip: string;
  detail: string;
}

export interface AttentionEntry {
  agent: Agent;
  reasons: AttentionReason[];
}

export function buildAttention({ agents, turns, tr }: {
  agents: Agent[];
  turns?: ReadonlyMap<string, HomeTurn>;
  tr: Tr;
}): AttentionEntry[] {
  const known = new Map(agents.map((agent) => [agent.id, agent]));
  const byAgent = new Map<string, AttentionReason[]>();
  const add = (agentId: string | null | undefined, reason: AttentionReason) => {
    if (agentId && known.has(agentId)) byAgent.set(agentId, [...(byAgent.get(agentId) ?? []), reason]);
  };
  for (const agent of agents) {
    const loop = detectTurnLoop(stepsFromLiveTurnEvents(turns?.get(agent.id)?.tool_events));
    if (loop) {
      add(agent.id, {
        key: `loop:${agent.id}:${loop.key}`,
        tone: loop.pattern === "contract" ? "err" : "warn",
        chip: tr("같은 일 반복", "Looping"),
        detail: formatLoopSummary(loop, tr),
      });
      continue;
    }
    if ((agent as Agent & { visual_status_code?: string }).visual_status_code !== "stuck-suspect") continue;
    add(agent.id, {
      key: `stuck:${agent.id}`,
      tone: "warn",
      chip: tr("멈춤 의심", "Maybe stuck"),
      detail: tr("도구를 실행한 뒤 5분 넘게 응답이 없어요", "No reply for 5+ minutes after a tool"),
    });
  }
  return [...byAgent].map(([id, reasons]) => ({ agent: known.get(id)!, reasons }));
}
