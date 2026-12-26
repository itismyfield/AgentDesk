import { ApiRequestError, request, type RequestOptions } from "./httpClient";

export type AuditProvider = "claude" | "codex" | "antigravity";

export type {
  AgentAnchor,
  AgentAnchorsResponse as AgentAnchors,
  PromptAuditOrigin as AuditOrigin,
  PromptAuditSection as PromptSection,
  PromptAuditSource as PromptSource,
} from "./generated/dashboardResponses";

const auditUrl = (agentId: string, path: string, provider: AuditProvider) => `/api/agents/${encodeURIComponent(agentId)}/${path}?provider=${provider}`;
const auditOptions = (signal?: AbortSignal): RequestOptions => ({ signal, cache: "no-store", suppressErrorToast: true });

export const getPromptAudit = (agentId: string, provider: AuditProvider, signal?: AbortSignal) =>
  request(auditUrl(agentId, "prompt-audit", provider), auditOptions(signal), "PromptAuditResponse");

export const getAgentAnchors = (agentId: string, provider: AuditProvider, signal?: AbortSignal) =>
  request(auditUrl(agentId, "anchors", provider), auditOptions(signal), "AgentAnchorsResponse");

export function isAuditBindingMissing(error: unknown): boolean {
  return error instanceof ApiRequestError && error.serverCode === "config" && error.status >= 400 && error.status < 500 && error.status !== 401;
}
