import { ApiRequestError, request, type RequestOptions } from "./httpClient";

export type AuditProvider = "claude" | "codex";

export type {
  AgentAnchor,
  AgentAnchorsResponse as AgentAnchors,
  PromptAuditOrigin as AuditOrigin,
  PromptAuditResponse as PromptAudit,
  PromptAuditSection as PromptSection,
  PromptAuditSource as PromptSource,
} from "./generated/dashboardResponses";

// The screen draws its own error states, so the global toast stays quiet; the server sends no-store.
const auditUrl = (agentId: string, path: string, provider: AuditProvider) => `/api/agents/${encodeURIComponent(agentId)}/${path}?provider=${provider}`;
const auditOptions = (signal?: AbortSignal): RequestOptions => ({ signal, cache: "no-store", suppressErrorToast: true });

export const getPromptAudit = (agentId: string, provider: AuditProvider, signal?: AbortSignal) =>
  request(auditUrl(agentId, "prompt-audit", provider), auditOptions(signal), "PromptAuditResponse");

export const getAgentAnchors = (agentId: string, provider: AuditProvider, signal?: AbortSignal) =>
  request(auditUrl(agentId, "anchors", provider), auditOptions(signal), "AgentAnchorsResponse");

/** The server answers an agent or provider without a usable channel with a 4xx `config` error, not only 404. */
export function isAuditBindingMissing(error: unknown): boolean {
  return error instanceof ApiRequestError && error.serverCode === "config" && error.status >= 400 && error.status < 500 && error.status !== 401;
}
