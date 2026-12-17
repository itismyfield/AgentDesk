import { generatedResponse, request } from "./httpClient";

const endpoint = (agentId: string) => `/api/agents/${encodeURIComponent(agentId)}/execution-node`;

export const getAgentExecutionNode = (agentId: string, signal?: AbortSignal) => request(
  endpoint(agentId), { signal, cache: "no-store", maxRetries: 0, suppressErrorToast: true },
  generatedResponse("AgentExecutionNodeResponse"),
);

export const setAgentExecutionNode = (agentId: string, nodeId: string | null) => request(
  endpoint(agentId), {
    method: "PUT", body: JSON.stringify({ default_node_id: nodeId }),
    maxRetries: 0, suppressErrorToast: true,
  }, generatedResponse("AgentExecutionNodeUpdateResponse"),
);
