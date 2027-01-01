import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ExternalLink } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { useHomeVisit } from "../../contexts/HomeVisit";
import { credentialScope } from "../../api/authState";
import { claimHomeStart, getUserSession, refusalReason } from "../../api/decisions";
import { randomHex } from "../../lib/randomHex";
import type { DashboardChangedPayload, WSEvent } from "../../types";
import { ConnectDeviceDialog } from "../decisions/ConnectDeviceDialog";
import { RuleItem, type DotTone } from "./KitPrimitives";

export type Tr = (ko: string, en: string) => string;

export const SESSION_KEY = ["user-session"] as const;
export const CALENDAR_KEY = ["calendar"] as const;
export const TASKS_KEY = ["my-tasks"] as const;
const GUIDE_URL = "https://github.com/itismyfield/AgentDesk/blob/main/docs/personal-integrations.md";

export const liveQuery = (wsConnected: boolean) => ({
  refetchOnWindowFocus: true,
  refetchInterval: wsConnected ? false : 60_000,
  retry: false,
  staleTime: 5_000,
} as const);

export function useDeviceSession(enabled = true) {
  const visit = useHomeVisit();
  const query = useQuery({
    queryKey: visit ? [...SESSION_KEY, "home", visit.key] : SESSION_KEY,
    queryFn: ({ signal }) => {
      if (!visit) return getUserSession(signal);
      const generation = credentialScope().generation;
      if (visit.generation !== generation) {
        visit.claimed = false; visit.pending = undefined; visit.viewer = undefined; visit.generation = generation;
      }
      if (visit.pending) return visit.pending;
      if (visit.claimed) return getUserSession(signal);
      visit.claimed = true;
      visit.pending = claimHomeStart().then(session => {
        if (visit.generation === generation) {
          visit.claimed = Boolean(session.user);
          visit.viewer = session.show_start ? session.user?.id : undefined;
        }
        return session;
      }).finally(() => { if (visit.generation === generation) visit.pending = undefined; });
      return visit.pending;
    },
    refetchOnWindowFocus: true, retry: false, enabled,
    ...(visit && { gcTime: 0 }),
  });
  return { ...query, showStart: Boolean(visit && query.data && (!query.data.user || visit.viewer === query.data.user.id)) };
}

export function useRefreshOnChange(topic: "calendar" | "my_task", queryKey: readonly string[]) {
  const client = useQueryClient();
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const refresh = () => {
      timer ??= setTimeout(() => {
        timer = undefined;
        void client.invalidateQueries({ queryKey });
      }, Math.random() * 1_000);
    };
    const onEvent = (event: Event) => {
      const detail = (event as CustomEvent<WSEvent>).detail;
      const changed = detail?.type === "dashboard_changed" && (detail.payload as DashboardChangedPayload | null)?.topic === topic;
      if (changed || detail?.type === "dashboard_resync") refresh();
    };
    window.addEventListener("pcd-ws-event", onEvent);
    window.addEventListener("pcd-ws-reconnected", refresh);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("pcd-ws-event", onEvent);
      window.removeEventListener("pcd-ws-reconnected", refresh);
    };
  }, [client, topic, queryKey]);
}

export function useDeviceConnection(tr: Tr) {
  const client = useQueryClient();
  const [asked, setAsked] = useState<{ followUp: string; then?: () => void } | null>(null);
  const dialog = asked ? (
    <ConnectDeviceDialog
      tr={tr}
      followUp={asked.followUp}
      onClose={() => setAsked(null)}
      onConnected={() => {
        setAsked(null);
        client.setQueryData(SESSION_KEY, { authenticated: true });
        void client.invalidateQueries({ queryKey: CALENDAR_KEY });
        void client.invalidateQueries({ queryKey: TASKS_KEY });
        asked.then?.();
      }}
    />
  ) : null;
  return {
    dialog,
    connect: setAsked,
    connectToSee: () => setAsked({ followUp: tr("누르면 내 일정과 할 일이 여기에 보여요.", "Your events and tasks appear here right after that.") }),
  };
}

async function needsDevice(error: unknown): Promise<boolean> {
  const reason = refusalReason(error);
  if (reason === "actor_required" || reason === "user_session_required") return true;
  if (reason !== "owner_required") return false;
  const session = await getUserSession().catch(() => null);
  return session?.authenticated === false;
}

export function usePersonalWrite({ queryKey, tr, onDone }: { queryKey: readonly string[]; tr: Tr; onDone?: () => void }) {
  const client = useQueryClient();
  const { connect, dialog } = useDeviceConnection(tr);
  const [refused, setRefused] = useState<{ reason: string | null } | null>(null);
  const write = useMutation({
    networkMode: "always",
    mutationFn: (send: () => Promise<unknown>) => send(),
    onMutate: () => setRefused(null),
    onSuccess: () => onDone?.(),
    onError: async (error, send) => {
      if (await needsDevice(error)) {
        connect({ followUp: tr("누르면 방금 한 일이 이어서 저장돼요.", "What you just did is saved right after that."), then: () => write.mutate(send) });
      } else {
        setRefused({ reason: refusalReason(error) });
      }
    },
    onSettled: () => client.invalidateQueries({ queryKey }),
  });
  return { send: write.mutate, busy: write.isPending, refused, dialog };
}

export function useRequestKey(): (body: unknown) => string {
  const last = useRef({ body: "", key: "" });
  return (value) => {
    const body = JSON.stringify(value);
    if (last.current.body !== body) last.current = { body, key: randomHex(16) };
    return last.current.key;
  };
}

export function SourceNotice({ tone, action, children }: { tone: DotTone; action?: ReactNode; children: ReactNode }) {
  return (
    <div role="status" className="flex min-w-0 flex-wrap items-center justify-between gap-2">
      <RuleItem tone={tone} className="flex-[1_1_16rem] text-[var(--fg-dim)] [word-break:keep-all]">{children}</RuleItem>
      {action}
    </div>
  );
}

export function GuideLink({ tr }: { tr: Tr }) {
  return (
    <a href={GUIDE_URL} target="_blank" rel="noopener noreferrer" className="inline-flex min-h-11 items-center gap-1.5 text-[13px] font-medium text-[var(--accent-fg)] hover:underline">
      {tr("연동 방법 보기", "How to set it up")}
      <ExternalLink size={13} aria-hidden />
    </a>
  );
}
