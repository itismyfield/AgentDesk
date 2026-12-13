import { z } from "zod";
import { coerceTimestampMs } from "../components/agent-manager/kanban-utils";
import type { AgentStatus } from "../types";

const text = z.string().nullable();
const provider = z.enum(["claude", "codex", "gemini", "copilot", "antigravity", "api"]);
export const knownProvider = (value: string | null) => provider.safeParse(value).data;

export function agentStatus(value: string | null): AgentStatus {
  if (value === "working" || value === "turn_active" || value === "awaiting_bg") return "working";
  if (value === "break" || value === "offline") return value;
  return value === "disconnected" ? "offline" : "idle";
}

export const agentStatusWire = z.object({
  id: z.string().min(1), name: z.string().optional(), name_ko: text.optional(),
  alias: text.optional(), avatar_emoji: text.optional(), cli_provider: text.optional(),
  status: text, session_info: text.optional(), discord_channel_id: text.optional(),
  discord_channel_alt: text.optional(), discord_channel_cc: text.optional(),
  discord_channel_cdx: text.optional(), discord_channel_id_codex: text.optional(),
});
export type AgentStatusPatch = z.output<typeof agentStatusWire>;

const agentWire = agentStatusWire.extend({
  name: z.string(), name_ko: text, avatar_emoji: text, cli_provider: text,
  personality: text, stats_tasks_done: z.number(), stats_tokens: z.number(),
  created_at: text, role_id: text.optional(), current_task_id: text.optional(),
  current_thread_channel_id: text.optional(), system_prompt: text.optional(),
  prompt_path: text.optional(), prompt_content: text.optional(),
}).passthrough();
export type AgentWire = z.input<typeof agentWire>;

const agent = agentWire.transform((row) => ({
  ...row,
  name_ko: row.name_ko ?? row.name,
  avatar_emoji: row.avatar_emoji ?? "",
  cli_provider: knownProvider(row.cli_provider),
  status: agentStatus(row.status),
  created_at: coerceTimestampMs(row.created_at),
}));

export const agents = z.object({ agents: z.array(agent) });
export const agentResult = z.object({ agent });
export const agentDetail = agentResult.or(z.object({
  error: z.string(), code: z.string(), context: z.record(z.string(), z.unknown()),
}));

const mutation = z.object({
  step: z.string(), idempotency_key: z.string(), target: z.string(), action: z.string(),
  status: z.string(), rollback_available: z.boolean(), validation: z.string(),
});
export const setupResult = z.object({
  ok: z.boolean(), dry_run: z.boolean(),
  created: z.array(mutation), skipped: z.array(mutation), rolled_back: z.array(mutation),
  planned: z.array(mutation),
  errors: z.array(z.object({ step: z.string(), message: z.string(), kind: z.string() })),
  transaction: z.object({ audit_log: text }),
});
export const duplicateResult = z.object({
  ok: z.boolean(), duplicate: z.literal(true), source_agent_id: z.string(), new_agent_id: z.string(),
  setup: setupResult, agent: agent.or(z.strictObject({ id: z.string().min(1) })).optional(),
});

export type AgentSetupResponse = z.output<typeof setupResult>;
export type DuplicateAgentResponse = AgentSetupResponse & Pick<z.output<typeof duplicateResult>, "agent" | "new_agent_id">;

export function setupFailure(body: unknown): AgentSetupResponse | undefined {
  const result = setupResult.or(duplicateResult).safeParse(body);
  if (!result.success) return undefined;
  return "setup" in result.data ? result.data.setup : result.data;
}
