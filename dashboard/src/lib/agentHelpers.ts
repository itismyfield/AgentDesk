import type { Agent } from "../types";

export type AgentLabelTranslator = (ko: string, en: string) => string;

export interface AgentTaskSummary {
  label: string;
  value: string;
}

/** Harness agents used by relay E2E runs; hidden from default lists. */
export function isTestAgent(agent: Pick<Agent, "id">): boolean {
  return /(^|-)e2e(-|$)/i.test(agent.id);
}
