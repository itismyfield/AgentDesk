import {
  duplicateAgent,
  setupAgent,
  type AgentDuplicateResponse,
  type AgentSetupRequest,
  type AgentSetupResponse,
  type DuplicateAgentRequest,
} from "./client";

export type { AgentSetupRequest, AgentSetupResponse, DuplicateAgentRequest };

export function dryRunSetupAgent(body: Omit<AgentSetupRequest, "dry_run">): Promise<AgentSetupResponse> {
  return setupAgent({ ...body, dry_run: true });
}

export function dryRunDuplicateAgent(
  sourceAgentId: string,
  body: Omit<DuplicateAgentRequest, "dry_run">,
): Promise<AgentDuplicateResponse> {
  return duplicateAgent(sourceAgentId, { ...body, dry_run: true });
}
