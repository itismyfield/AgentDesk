import { useCallback, useMemo } from "react";
import { useLocation, useNavigate, useSearchParams, type NavigateOptions } from "react-router";
import type { AuditProvider } from "../../api/promptAudit";
import type { Agent } from "../../types";
import { auditAgents, auditProviders, defaultAuditProvider, isAuditTestAgent } from "./auditModel";

export type AuditTab = "prompts" | "anchors";
export type AuditSelection = ReturnType<typeof useAuditSelection>;

export function useAuditSelection(agents: Agent[], phone: boolean) {
  const [params, setParams] = useSearchParams();
  const location = useLocation();
  const navigate = useNavigate();
  const tab: AuditTab = params.get("tab") === "anchors" ? "anchors" : "prompts";
  const list = useMemo(() => auditAgents(agents), [agents]);
  const requested = list.find((agent) => agent.id === params.get("agent"));
  const agent = requested ?? (phone ? undefined : list.find((item) => !isAuditTestAgent(item)));
  const providers = agent ? auditProviders(agent) : [];
  const fallback = agent ? defaultAuditProvider(agent) : null;
  const provider = providers.find((item) => item === params.get("provider")) ?? fallback;

  const update = useCallback((patch: Record<string, string | null>, options?: NavigateOptions) => {
    setParams((current) => {
      const next = new URLSearchParams(current);
      for (const [key, value] of Object.entries(patch)) {
        if (value) next.set(key, value);
        else next.delete(key);
      }
      return next;
    }, options);
  }, [setParams]);

  const swap = { replace: true, state: location.state };
  const selectTab = (next: AuditTab) => update({ tab: next === "prompts" ? null : next }, swap);
  const selectProvider = (next: AuditProvider) => update({ agent: agent?.id ?? null, provider: next === fallback ? null : next }, swap);
  const selectAgent = (id: string) => {
    if (id !== requested?.id) update({ agent: id, provider: null }, { state: { auditPicked: true } });
  };
  const back = () => {
    if ((location.state as { auditPicked?: boolean } | null)?.auditPicked) navigate(-1);
    else update({ agent: null, provider: null }, { replace: true });
  };

  return { tab, list, agent, providers, provider, selectTab, selectAgent, selectProvider, back };
}
