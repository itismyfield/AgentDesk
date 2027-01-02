import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import type { Agent, DashboardChangedPayload, DispatchedSession, WSEvent } from "../types";
import * as api from "../api/client";
import { localeName, useI18n, type UiLanguage } from "../i18n";
import { isTestAgent } from "../lib/agentHelpers";
import { pollWhileVisible } from "../lib/pollWhileVisible";
import { applySessionOverlay, mergeAgentStatus, showSessionActivity } from "./session-overlay";

interface WorkspaceContextValue {
  agents: Agent[];
  agentsFailed: boolean;
  sessions: DispatchedSession[];
  setSessions: React.Dispatch<React.SetStateAction<DispatchedSession[]>>;
  sessionsFailed: boolean;
  visibleDispatchedSessions: DispatchedSession[];
  agentsWithDispatched: Agent[];
  refreshAgents: () => void;
  refreshSessions: () => void;
}

const AGENT_NEWS = {
  started: { level: "info", ko: "일을 시작했어요", en: "started working", ja: "作業開始", zh: "开始工作" },
  finished: { level: "success", ko: "일을 끝냈어요", en: "finished working", ja: "作業完了", zh: "完成工作" },
} as const;

const WorkspaceContext = createContext<WorkspaceContextValue | null>(null);

interface WorkspaceProviderProps {
  initialAgents: Agent[] | null;
  initialSessions?: DispatchedSession[] | null;
  pushNotification: (msg: string, level: "info" | "success" | "warning" | "error", key?: string) => void;
  language?: string | null;
  children: ReactNode;
}

export function WorkspaceProvider({
  initialAgents,
  initialSessions,
  pushNotification,
  language,
  children,
}: WorkspaceProviderProps) {
  const [agents, setAgents] = useState<Agent[]>(initialAgents ?? []);
  const [agentsFailed, setAgentsFailed] = useState(initialAgents === null);
  const [sessions, setSessions] = useState<DispatchedSession[]>(initialSessions ?? []);
  const [sessionsFailed, setSessionsFailed] = useState(initialSessions === null);
  const seededSessionsRef = useRef(initialSessions !== undefined);
  const i18n = useI18n(language);
  const lang: UiLanguage = i18n.__fromProvider || language ? i18n.language : "ko";
  const langRef = useRef<UiLanguage>(lang);
  langRef.current = lang;

  useEffect(() => {
    if (seededSessionsRef.current || initialSessions === undefined) return;
    seededSessionsRef.current = true;
    if (initialSessions === null) {
      setSessionsFailed(true);
      return;
    }
    setSessionsFailed(false);
    setSessions((prev) => {
      if (prev.length === 0) return initialSessions;
      const seen = new Set(prev.map((s) => s.id));
      return [...prev, ...initialSessions.filter((s) => !seen.has(s.id))];
    });
  }, [initialSessions]);

  const sessionAwareAgents = useMemo(() => applySessionOverlay(agents, sessions), [agents, sessions]);
  const agentsRef = useRef<Agent[]>(sessionAwareAgents);
  useEffect(() => { agentsRef.current = sessionAwareAgents; }, [sessionAwareAgents]);

  const refreshAgents = useCallback((reason?: "resync") => {
    const options = reason === "resync" ? { shareInflight: false } : { maxRetries: 0 };
    api.getAgents({ suppressErrorToast: true, ...options }).then((next) => {
      setAgents(next);
      setAgentsFailed(false);
    }).catch(() => {});
  }, []);

  useEffect(() => {
    if (agentsFailed) return pollWhileVisible(refreshAgents, 30_000);
  }, [agentsFailed, refreshAgents]);

  const refreshSessions = useCallback((reason?: "resync") => {
    const options = reason === "resync" ? {} : { maxRetries: 0 };
    api.getDispatchedSessions("live", { suppressErrorToast: true, shareInflight: false, ...options }).then((next) => {
      setSessions(next);
      setSessionsFailed(false);
    }).catch(() => {});
  }, []);

  const pushNotificationRef = useRef(pushNotification);
  useEffect(() => { pushNotificationRef.current = pushNotification; }, [pushNotification]);

  useEffect(() => {
    if (!sessionsFailed) return;
    let active = true;
    let generation = 0;
    const load = () => {
      const requestId = ++generation;
      api.getDispatchedSessions("live", { suppressErrorToast: true, maxRetries: 0 })
        .then((next) => {
          if (!active || requestId !== generation) return;
          setSessions(next);
          setSessionsFailed(false);
        })
        .catch(() => {});
    };
    load();
    const stop = pollWhileVisible(load, 30_000);
    return () => { active = false; stop(); };
  }, [sessionsFailed]);

  useEffect(() => {
    function showAgentStatus(a: Agent) {
      const previous = agentsRef.current.find((agent) => agent.id === a.id);
      const curLang = langRef.current;
      const label =
        (a.name || a.name_ko
          ? localeName(curLang, { ...a, name: a.name || a.name_ko || "agent" })
          : "") || "agent";
      const news = previous?.status === a.status || isTestAgent(a) ? null
        : a.status === "working" ? AGENT_NEWS.started
          : a.status === "idle" && previous?.status === "working" ? AGENT_NEWS.finished : null;
      if (news) pushNotificationRef.current(`${label} ${news[curLang]}`, news.level, `agent:${a.id}`);
      setAgents((prev) => mergeAgentStatus(prev, a));
    }
    function handleWs(e: Event) {
      const event = (e as CustomEvent<WSEvent>).detail;
      switch (event.type) {
        case "agent_status":
          showAgentStatus(event.payload as Agent);
          break;
        case "dashboard_changed": {
          const change = event.payload as DashboardChangedPayload | null;
          if (change?.topic !== "agent" || !change.hint || !("working" in change.hint)) break;
          const { working, session } = change.hint;
          const agent = agentsRef.current.find(({ id }) => id === change.id);
          if (!working && agent?.status === "working") showAgentStatus({ ...agent, status: "idle" });
          if (session) setSessions((prev) => showSessionActivity(prev, session));
          break;
        }
        case "agent_created":
        case "agent_deleted":
          refreshAgents();
          break;
        case "dashboard_resync":
          refreshAgents("resync");
          refreshSessions("resync");
          break;
        case "dispatched_session_new": {
          const s = event.payload as DispatchedSession;
          setSessions((prev) => [s, ...prev.filter((p) => p.id !== s.id)]);
          break;
        }
        case "dispatched_session_update": {
          const s = event.payload as DispatchedSession;
          setSessions((prev) => prev.map((p) => (p.id === s.id ? s : p)));
          break;
        }
        case "dispatched_session_disconnect": {
          const id = (event.payload as { id: string }).id;
          setSessions((prev) =>
            prev.map((p) => (p.id === id ? { ...p, status: "disconnected" as const } : p)),
          );
          break;
        }
      }
    }
    window.addEventListener("pcd-ws-event", handleWs);
    return () => window.removeEventListener("pcd-ws-event", handleWs);
  }, [refreshAgents, refreshSessions]);

  const visibleDispatchedSessions = useMemo(
    () => sessions.filter((s) => s.status !== "disconnected" && !s.linked_agent_id),
    [sessions],
  );

  const contextValue = useMemo<WorkspaceContextValue>(
    () => ({
      agents: sessionAwareAgents,
      agentsFailed,
      sessions,
      setSessions,
      sessionsFailed,
      visibleDispatchedSessions,
      agentsWithDispatched: sessionAwareAgents,
      refreshAgents,
      refreshSessions,
    }),
    [sessionAwareAgents, sessions, agentsFailed, sessionsFailed, visibleDispatchedSessions, refreshAgents, refreshSessions],
  );

  return (
    <WorkspaceContext.Provider value={contextValue}>
      {children}
    </WorkspaceContext.Provider>
  );
}

export function useWorkspace(): WorkspaceContextValue {
  const ctx = useContext(WorkspaceContext);
  if (!ctx) throw new Error("useWorkspace must be used within WorkspaceProvider");
  return ctx;
}

export function useWorkspaceAgents(): Agent[] | null {
  return useContext(WorkspaceContext)?.agents ?? null;
}

export function useWorkspaceAgentsRetry(): (() => void) | null {
  const ctx = useContext(WorkspaceContext);
  return ctx?.agentsFailed ? ctx.refreshAgents : null;
}
