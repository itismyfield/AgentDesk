import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import { getDecision, listDecisions, type Decision } from "../../api/decisions";
import { isTestAgent } from "../../lib/agentHelpers";
import { useDeviceSession } from "../common/personalData";
import type { DotTone } from "../common/KitPrimitives";

type Tr = (ko: string, en: string) => string;

export const DECISIONS_KEY = ["decisions"] as const;
export const decisionPath = (id: string) => `/decisions?id=${encodeURIComponent(id)}`;
export const isTestDecision = ({ agent_id: id }: Pick<Decision, "agent_id">) => isTestAgent({ id });

export function decisionHeading(decision: Decision): string {
  const line = (value?: string | null) => value?.replace(/\s+/g, " ").trim() || "";
  const project = [line(decision.project_name), line(decision.item_title)].filter(Boolean).join(" / ");
  return [line(decision.agent_name) || line(decision.agent_id), project].filter(Boolean).join(" · ");
}

const useViewer = () => useDeviceSession().data?.user?.id ?? null;

const LIVE = { gcTime: 0, refetchOnWindowFocus: true, retry: false, staleTime: 5_000 } as const;

export const useOpenDecisions = () => useQuery({
  queryKey: [...DECISIONS_KEY, "open", useViewer()],
  queryFn: ({ signal }) => listDecisions("open", null, signal),
  ...LIVE,
});

export const usePastDecisions = (enabled: boolean) => useInfiniteQuery({
  queryKey: [...DECISIONS_KEY, "past", useViewer()],
  queryFn: ({ pageParam, signal }) => listDecisions("all", pageParam, signal),
  initialPageParam: null as string | null,
  getNextPageParam: (page) => page.next_cursor,
  enabled,
  ...LIVE,
});

export const decisionKey = (id: string | null, viewer: string | null) => [...DECISIONS_KEY, "one", id, viewer];

export const useDecision = (id: string | null, listed: Decision | undefined) => useQuery({
  queryKey: decisionKey(id, useViewer()),
  queryFn: ({ signal }) => getDecision(id!, signal),
  enabled: Boolean(id),
  placeholderData: listed,
  ...LIVE,
});

export function decisionStatus(decision: Decision, tr: Tr): { tone: DotTone; label: string } {
  const { lifecycle, selection, delivery, discord } = decision;
  if (lifecycle === "selecting") return { tone: "info", label: tr("에이전트에게 전달하고 있어요", "Being delivered to the agent") };
  if (lifecycle === "open") {
    if (discord.publication === "post_failed") return { tone: "err", label: tr("Discord에 올리지 못해 아직 고를 수 없어요", "Not posted to Discord, so it cannot be answered yet") };
    if (discord.publication !== "published") return { tone: "neutral", label: tr("Discord에 올리는 중이에요", "Being posted to Discord") };
    if (decision.not_selectable_reason === "forum_only") return { tone: "info", label: tr("Decision 포럼에서만 선택할 수 있어요", "Choose in the Decision forum only") };
    return { tone: "warn", label: tr("답을 기다리고 있어요", "Waiting for your answer") };
  }
  if (!selection) return { tone: "neutral", label: tr("고르지 않고 닫혔어요", "Closed without a choice") };
  if (delivery === "failed") return { tone: "err", label: tr("에이전트에게 전달하지 못했어요", "Could not be delivered to the agent") };
  if (delivery === "unknown_closed") return { tone: "err", label: tr("전달됐는지 확인하지 못했어요", "Delivery could not be confirmed") };
  if (delivery === "delivered") return { tone: "ok", label: tr("에이전트에게 전달했어요", "Delivered to the agent") };
  return { tone: "ok", label: tr("답을 기록했어요", "Answer recorded") };
}

export function refusalText(reason: string | null, tr: Tr): string {
  switch (reason) {
    case "already_selected": return tr("다른 곳에서 먼저 골랐어요. 기록된 답을 보여 드려요.", "It was already answered elsewhere. Showing the recorded answer.");
    case "decision_closed": return tr("이미 닫힌 결정이에요.", "This decision is already closed.");
    case "decision_not_published": return tr("아직 Discord에 올라가지 않아 고를 수 없어요.", "It is not on Discord yet, so it cannot be answered.");
    case "owner_required": return tr("이 결정은 소유자만 답할 수 있어요.", "Only the owner can answer.");
    default: return tr("보내지 못했어요. 잠시 뒤 다시 눌러 주세요.", "Could not send it. Please try again shortly.");
  }
}
