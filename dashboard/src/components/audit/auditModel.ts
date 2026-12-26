import { isAuditBindingMissing, type AuditOrigin, type AuditProvider, type PromptSection, type PromptSource } from "../../api/promptAudit";
import { isTestAgent } from "../../lib/agentHelpers";
import type { Agent } from "../../types";

type Tr = (ko: string, en: string) => string;
type BoundAgent = Pick<Agent, "id" | "cli_provider" | "discord_channel_id" | "discord_channel_alt" | "discord_channel_cc" | "discord_channel_cdx">;

const bound = (value: string | null | undefined) => Boolean(value?.trim());

export function auditProviders(agent: BoundAgent): AuditProvider[] {
  const list: AuditProvider[] = [];
  if (bound(agent.discord_channel_cc)) list.push("claude");
  if (bound(agent.discord_channel_cdx) || bound(agent.discord_channel_alt)) list.push("codex");
  const primary = agent.discord_channel_id?.trim();
  if (agent.cli_provider === "antigravity") {
    if (primary && primary !== agent.discord_channel_cc?.trim()) list.push("antigravity");
  } else if (list.length === 0 && primary) list.push(agent.cli_provider === "codex" ? "codex" : "claude");
  return list;
}

export function defaultAuditProvider(agent: BoundAgent): AuditProvider | null {
  const list = auditProviders(agent);
  return list.find((provider) => provider === agent.cli_provider) ?? list[0] ?? null;
}

export function isAuditTestAgent(agent: Pick<Agent, "id"> & { name?: string | null; name_ko?: string | null }): boolean {
  return isTestAgent(agent) || /e2e/i.test(agent.id) || /e2e/i.test(agent.name ?? "") || /e2e/i.test(agent.name_ko ?? "");
}

export function auditAgents<T extends BoundAgent & { name?: string | null; name_ko?: string | null }>(agents: T[]): T[] {
  const listed = agents.filter((agent) => auditProviders(agent).length > 0);
  return [...listed.filter((agent) => !isAuditTestAgent(agent)), ...listed.filter(isAuditTestAgent)];
}

export function matchesAgent(agent: Pick<Agent, "id" | "name" | "name_ko">, query: string): boolean {
  const needle = query.trim().toLowerCase();
  return !needle || [agent.id, agent.name, agent.name_ko].some((value) => value?.toLowerCase().includes(needle));
}

export type AuditState = "loading" | "ready" | "unavailable" | "unbound" | "error";

export function auditState(error: unknown, origin: AuditOrigin | undefined): AuditState {
  if (error) return isAuditBindingMissing(error) ? "unbound" : "error";
  if (!origin) return "loading";
  return origin === "unavailable" ? "unavailable" : "ready";
}

const SECTION_LABELS: Record<string, [string, string]> = {
  role_prompt: ["역할 정의", "Role definition"],
  shared_agent_rules: ["공유 규칙", "Shared rules"],
  shared_knowledge: ["공유 지식", "Shared knowledge"],
  memento_anchors: ["메멘토 앵커", "Memento anchors"],
  queued_turn_rules: ["밀린 요청 규칙", "Queued turn rules"],
  tool_output_efficiency: ["도구 출력 규칙", "Tool output rules"],
  context_compression: ["맥락 압축 규칙", "Context compression"],
  memory_guidance: ["기억 사용 안내", "Memory guidance"],
  api_friction_guidance: ["ADK API 안내", "ADK API guidance"],
  role_binding_contract: ["채널 역할 연결", "Channel role binding"],
  agentdesk_runtime_guide: ["AgentDesk 사용 안내", "AgentDesk guide"],
  runtime: ["실행 정보", "Runtime context"],
};

export function sectionLabels(sections: Pick<PromptSection, "name">[], tr: Tr): string[] {
  const labels = sections.map(({ name }) => (SECTION_LABELS[name] ? tr(...SECTION_LABELS[name]) : name));
  const seen = new Map<string, number>();
  return labels.map((label) => {
    if (labels.indexOf(label) === labels.lastIndexOf(label)) return label;
    const n = (seen.get(label) ?? 0) + 1;
    seen.set(label, n);
    return `${label} ${n}`;
  });
}

export const PROMPT_SOURCES: PromptSource[] = ["canon_file", "memento", "runtime", "conditional"];

const SOURCE_LABELS: Record<PromptSource, [string, string]> = {
  canon_file: ["원본 파일", "Canon file"],
  memento: ["메멘토", "Memento"],
  runtime: ["실행 정보", "Runtime"],
  conditional: ["조건부", "Conditional"],
};

export const sourceLabel = (source: PromptSource, tr: Tr) => tr(...SOURCE_LABELS[source]);

export function sourceShares(sections: Pick<PromptSection, "source" | "chars">[]) {
  const total = sections.reduce((sum, section) => sum + section.chars, 0);
  return PROMPT_SOURCES.map((source) => {
    const chars = sections.reduce((sum, section) => (section.source === source ? sum + section.chars : sum), 0);
    return { source, chars, percent: total ? Math.round((chars / total) * 100) : 0 };
  });
}

export function fullPromptText(sections: Pick<PromptSection, "text">[]): string {
  return sections.reduce((all, { text }) => (!all || all.endsWith("\n") || text.startsWith("\n") ? all + text : `${all}\n\n${text}`), "");
}
