import type { Agent } from "../types";

export function isTestAgent(agent: Pick<Agent, "id">): boolean {
  return /(^|-)e2e(-|$)/i.test(agent.id);
}
