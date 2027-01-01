import { useCallback, useEffect, useMemo, useState, type CSSProperties, type FormEvent, type KeyboardEvent, type ReactNode } from "react";
import { useQueries, useQueryClient } from "@tanstack/react-query";
import { CalendarClock, ExternalLink, Hash, Layers, MessageSquare, Play, Settings, Terminal } from "lucide-react";
import { request } from "../api/httpClient";
import { runNowResponse, type RoutineRecord } from "../api/routines";
import { getSettingsConfig } from "../api/settingsRuntime";
import type { Agent, DispatchedSession } from "../types";
import { localeName } from "../i18n";
import { isTestAgent } from "../lib/agentHelpers";
import { plainLine } from "../lib/plainLine";
import { CommandMenu, type CommandMenuCommand, type CommandMenuGroup, type CommandMenuLabels } from "../kit/pro/command-menu";
import AgentPersona from "./AgentPersona";
import { filterCommandGroups } from "./commandPaletteSearch";
import { startActions } from "./startActions";
import { conversationPath, hitSentence, searchMoreText, useConversationSearch } from "./agent-manager/agentConversationModel";
import { unlinkedSessionTitle } from "./home/homeModel";
import type { Notification } from "./NotificationCenter";
import { boardOptions, useProjects } from "./projects/projectQueries";
import { countsLine, isFinished, isOpenProject, itemNumber, projectPath } from "./projects/projectView";
import { SETTINGS_CATEGORIES, settingKeyMeta } from "./settings/SettingsCopy";
import type { ConfigEntry } from "./settings/SettingsModel";

function searchTerms(...values: Array<string | number | null | undefined>): string[] {
  return values
    .map((value) => (value == null ? "" : String(value).trim()))
    .filter((value) => value.length > 0);
}

interface PaletteRoute {
  id: string;
  labelKo: string;
  labelEn: string;
  icon: ReactNode;
}

export interface CommandPaletteProps {
  agents: Agent[];
  sessions?: DispatchedSession[];
  routines?: RoutineRecord[];
  configEntries?: ConfigEntry[];
  isKo: boolean;
  onSelectAgent: (agent: Agent) => void;
  onNavigate: (view: string) => void;
  onNotify?: (message: string, type?: Notification["type"]) => void;
  onClose: () => void;
  routes: PaletteRoute[];
}

const OVERLAY_STYLE = { "--aui-overlay": "var(--th-modal-overlay)" } as CSSProperties;

const PALETTE_LIST_MASK_CSS = `
.adk-command-palette .aui-command-menu-list {
  scroll-padding-bottom: 24px;
  -webkit-mask-image: linear-gradient(to bottom, #000 0%, #000 calc(100% - 8px), transparent 100%);
  mask-image: linear-gradient(to bottom, #000 0%, #000 calc(100% - 8px), transparent 100%);
}
.adk-command-palette .aui-command-menu-list-content {
  padding-bottom: 24px;
}
`;

const INDEXED_SETTING_KEYS = [
  "dispatchRateLimitGateEnabled",
  "dispatchRateLimitGateDangerPct",
  "rateLimitWarningPct",
  "rateLimitDangerPct",
  "rateLimitStaleSec",
  "context_compact_percent_codex",
  "language",
  "theme",
  "server_port",
];

const IDLE_PREVIEW_LIMIT = 8;
const FOUND_CONVERSATIONS = 5;
const LETTERS_BEFORE_MATCH = 16;

export default function CommandPalette({
  agents,
  sessions = [],
  routines: suppliedRoutines,
  configEntries: suppliedConfigEntries,
  isKo,
  onSelectAgent,
  onNavigate,
  onNotify,
  onClose,
  routes,
}: CommandPaletteProps) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const [query, setQuery] = useState("");
  const [opener] = useState(() => (document.activeElement instanceof HTMLElement ? document.activeElement : null));
  useEffect(() => () => {
    if (opener?.isConnected && opener !== document.body) opener.focus({ preventScroll: true });
  }, [opener]);

  const [fetchedRoutines, setFetchedRoutines] = useState<RoutineRecord[]>([]);
  const [fetchedConfig, setFetchedConfig] = useState<ConfigEntry[]>([]);

  useEffect(() => {
    let active = true;
    if (!suppliedRoutines) {
      request("/api/routines", { suppressErrorToast: true }, "RoutineListResponse")
        .then((res) => { if (active) setFetchedRoutines(res.routines ?? []); })
        .catch(() => {});
    }
    if (!suppliedConfigEntries) {
      getSettingsConfig()
        .then((res) => { if (active) setFetchedConfig(res.entries ?? []); })
        .catch(() => {});
    }
    return () => { active = false; };
  }, [suppliedRoutines, suppliedConfigEntries]);

  const hasQuery = query.trim().length > 0;
  const client = useQueryClient();
  const allProjects = useProjects().data;
  const projects = useMemo(() => (allProjects ?? []).filter(isOpenProject), [allProjects]);
  const tasks = useQueries({
    queries: projects.map((project) => ({ ...boardOptions(client, project.id), enabled: hasQuery })),
    combine: (reads) => reads.flatMap((read, index) => (read.data?.items ?? []).flatMap((item) => (isFinished(item) ? [] : [{ item, project: projects[index].name }]))),
  });
  const routines = suppliedRoutines ?? fetchedRoutines;
  const configEntries = suppliedConfigEntries ?? fetchedConfig;

  const pick = useCallback((run: () => void) => () => {
    run();
    onClose();
  }, [onClose]);

  const runRoutineNow = useCallback((routine: RoutineRecord) => () => {
    onClose();
    void request(`/api/routines/${encodeURIComponent(routine.id)}/run-now`, {
      method: "POST",
      maxRetries: 0,
      suppressErrorToast: true,
    }, runNowResponse)
      .then(() => {
        onNotify?.(tr(`${routine.name} 루틴을 지금 실행했어요.`, `Started routine ${routine.name}.`), "success");
      })
      .catch((error) => {
        onNotify?.(
          error instanceof Error ? error.message : tr(`${routine.name} 실행에 실패했어요.`, `Failed to run ${routine.name}.`),
          "error",
        );
      });
  }, [onClose, onNotify, tr]);

  const groups = useMemo<CommandMenuGroup[]>(() => {
    const realAgents = agents.filter(
      (agent) => !agent.id.startsWith("dispatched:") && (hasQuery || !isTestAgent(agent)),
    );

    const projectCommands = projects.map((project): CommandMenuCommand => ({
      id: `project:${project.id}`,
      label: project.name,
      hint: countsLine(project, tr),
      icon: <Layers />,
      keywords: searchTerms(project.id, project.name, project.repo),
      onSelect: pick(() => onNavigate(projectPath(project.id))),
    }));

    const taskCommands = tasks.map(({ item, project }): CommandMenuCommand => ({
      id: `item:${item.project_id}:${item.id}`,
      label: [itemNumber(item), plainLine(item.title)].filter(Boolean).join(" "),
      hint: project,
      icon: <Hash />,
      keywords: searchTerms(item.id, itemNumber(item), item.issue?.number, item.title, project, ...item.labels),
      onSelect: pick(() => onNavigate(projectPath(item.project_id, item.id))),
    }));

    const sessionCommands: CommandMenuCommand[] = sessions
      .filter((session) => !session.linked_agent_id && session.status !== "disconnected")
      .map((session) => {
        const title = unlinkedSessionTitle(session);
        return {
          id: `session:${session.id}`,
          label: title,
          hint: searchTerms(session.provider, session.status, session.session_info?.split("\n")[0]?.trim()).join(" · ") || undefined,
          icon: <Terminal />,
          keywords: searchTerms(title, session.session_key, session.name, session.provider, session.model, session.status, session.session_info),
          onSelect: pick(() => onNavigate("/agents")),
        };
      });

    const routineCommands: CommandMenuCommand[] = routines
      .filter((routine) => routine.status !== "detached")
      .flatMap((routine): CommandMenuCommand[] => [
        {
          id: `routine:${routine.id}`,
          label: routine.name,
          hint: searchTerms(routine.schedule, routine.status).join(" · ") || undefined,
          icon: <CalendarClock />,
          keywords: searchTerms(routine.id, routine.name, routine.script_ref, routine.schedule, routine.status),
          onSelect: pick(() => onNavigate("/routines")),
        },
        {
          id: `routine-run:${routine.id}`,
          label: tr(`지금 실행: ${routine.name}`, `Run now: ${routine.name}`),
          hint: tr("루틴 즉시 실행", "Trigger routine immediately"),
          icon: <Play />,
          keywords: searchTerms("지금 실행", "run now", routine.id, routine.name, routine.script_ref),
          onSelect: runRoutineNow(routine),
        },
      ]);

    const configMap = new Map(configEntries.map((entry) => [entry.key, entry]));
    const allSettingKeys = [...new Set([...INDEXED_SETTING_KEYS, ...configEntries.map((entry) => entry.key)])];
    const categoryName = (id: string) => {
      const cat = SETTINGS_CATEGORIES.find((entry) => entry.id === id);
      return cat ? (isKo ? cat.ko : cat.en) : id;
    };
    const settingCommands: CommandMenuCommand[] = allSettingKeys.map((key) => {
      const meta = settingKeyMeta(key);
      const entry = configMap.get(key);
      const category = meta?.category ?? (entry?.category as typeof SETTINGS_CATEGORIES[number]["id"] | undefined) ?? "other";
      const label = (isKo ? meta?.labelKo ?? entry?.label_ko : meta?.labelEn ?? entry?.label_en) || key;
      return {
        id: `setting:${key}`,
        label: label === key ? key : `${label} (${key})`,
        hint: categoryName(category),
        icon: <Settings />,
        keywords: searchTerms(key, label, meta?.descKo, meta?.descEn, category, categoryName(category)),
        onSelect: pick(() => onNavigate(`/settings?category=${encodeURIComponent(category)}`)),
      };
    });

    const limitIdle = <T,>(items: T[]) => (hasQuery ? items : items.slice(0, IDLE_PREVIEW_LIMIT));

    return [
      {
        id: "start-actions",
        label: tr("이런 일을 시작해요", "Get started"),
        recommended: false,
        commands: startActions(isKo).map(({ path, ...action }) => ({ ...action, onSelect: pick(() => onNavigate(path)) })),
      },
      {
        id: "navigate",
        label: tr("이동", "Navigate"),
        recommended: false,
        commands: routes.map((route) => ({
          id: route.id,
          label: tr(route.labelKo, route.labelEn),
          icon: route.icon,
          keywords: [route.id],
          onSelect: pick(() => onNavigate(route.id)),
        })),
      },
      {
        id: "agents",
        label: tr("에이전트", "Agents"),
        recommended: false,
        commands: realAgents.map((agent) => ({
          id: agent.id,
          label: localeName(isKo ? "ko" : "en", agent),
          hint: searchTerms(agent.cli_provider, agent.status).join(" · ") || undefined,
          icon: <AgentPersona agent={agent} size={24} />,
          keywords: searchTerms(agent.id, agent.name, agent.name_ko, agent.avatar_emoji, agent.cli_provider, agent.status),
          onSelect: pick(() => onSelectAgent(agent)),
        })),
      },
      {
        id: "sessions",
        label: tr("미연결 세션", "Unlinked sessions"),
        recommended: false,
        commands: limitIdle(sessionCommands),
      },
      {
        id: "projects",
        label: tr("프로젝트", "Projects"),
        recommended: false,
        commands: limitIdle(projectCommands),
      },
      {
        id: "tasks",
        label: tr("일감", "Items"),
        recommended: false,
        commands: limitIdle(taskCommands),
      },
      {
        id: "routines",
        label: tr("루틴", "Routines"),
        recommended: false,
        commands: limitIdle(routineCommands),
      },
      {
        id: "settings",
        label: tr("설정", "Settings"),
        recommended: false,
        commands: limitIdle(settingCommands),
      },
    ].filter((group) => group.commands.length > 0);
  }, [agents, configEntries, hasQuery, isKo, onNavigate, onSelectAgent, pick, projects, routes, routines, runRoutineNow, sessions, tasks, tr]);

  const search = useConversationSearch(query, null, FOUND_CONVERSATIONS);
  const conversations = ((): CommandMenuGroup[] => {
    if (!search.asked) return [];
    const keywords = [query.trim()];
    const note = (id: string, label: string, onSelect?: () => void): CommandMenuCommand =>
      ({ id: `conversation-${id}`, label, icon: <MessageSquare />, keywords, disabled: !onSelect, onSelect });
    const commands = search.hits.flatMap((hit): CommandMenuCommand[] => {
      const { before, match, after } = hitSentence(hit);
      const who = agents.find((agent) => agent.id === hit.agent_id);
      const hint = [
        who ? localeName(isKo ? "ko" : "en", who) : hit.agent_name,
        new Date(hit.created_at).toLocaleString(isKo ? "ko-KR" : "en-US", { dateStyle: "medium", timeStyle: "short" }),
      ].join(" · ");
      const open: CommandMenuCommand = {
        id: `conversation:${hit.turn_id}`,
        label: `${[...before].slice(-LETTERS_BEFORE_MATCH).join("")}${match}${after}`.replace(/\s+/g, " ").trim(),
        hint,
        icon: <MessageSquare />,
        keywords,
        onSelect: pick(() => onNavigate(conversationPath(hit))),
      };
      const url = hit.discord_url;
      return url ? [open, {
        id: `conversation-discord:${hit.turn_id}`,
        label: tr("Discord의 원래 글 열기", "Open the original Discord message"),
        hint,
        icon: <ExternalLink />,
        keywords,
        onSelect: pick(() => { window.open(url, "_blank", "noopener,noreferrer"); }),
      }] : [open];
    });
    if (search.failed) commands.push(note("failed", tr("대화를 찾지 못했어요. 다시 찾기", "Could not search conversations. Retry"), search.readMore));
    else if (search.reading) commands.push(note("reading", tr("대화를 찾는 중이에요.", "Searching conversations…")));
    else if (search.more) commands.push(note("more", searchMoreText(search.searchedTo, tr), search.readMore));
    return commands.length ? [{ id: "conversations", label: tr("대화", "Conversations"), recommended: false, commands }] : [];
  })();

  const labels: Partial<CommandMenuLabels> = {
    launch: tr("명령 팔레트 열기", "Open command palette"),
    search: tr("에이전트, 프로젝트, #이슈, 세션, 루틴, 설정, 대화 검색", "Search agents, projects, #issues, sessions, routines, settings, conversations"),
    enter: tr("열기", "Enter"),
    detailsShow: tr("설명 보기 (F2)", "Show details (F2)"),
    detailsHide: tr("설명 숨기기 (F2)", "Hide details (F2)"),
    close: tr("명령 팔레트 닫기", "Close command palette"),
    details: tr("항목 설명", "Details"),
    list: tr("검색 결과", "Search results"),
    empty: tr("보여 줄 항목이 없어요.", "Nothing to show."),
    noMatch: tr("맞는 항목이 없어요.", "No results."),
    groupMove: tr("다음 묶음", "Next group"),
    searchKey: tr("찾기", "Search"),
  };

  const closeOnEscape = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "Escape") return;
    event.preventDefault();
    event.stopPropagation();
    onClose();
  };

  return (
    <div
      className="fixed inset-0 z-[100] flex items-start justify-center px-4 pt-[8dvh]"
      style={OVERLAY_STYLE}
      onKeyDownCapture={closeOnEscape}
      onChange={(event: FormEvent<HTMLDivElement>) => {
        if (event.target instanceof HTMLInputElement) setQuery(event.target.value);
      }}
    >
      <style>{PALETTE_LIST_MASK_CSS}</style>
      <CommandMenu
        open
        modal
        autoFocus
        className="adk-command-palette"
        groups={[...filterCommandGroups(groups, query), ...conversations]}
        onClose={onClose}
        label={tr("명령 팔레트", "Command Palette")}
        placeholder={tr("검색... (에이전트, 프로젝트, #이슈번호, 세션, 루틴, 설정 키, 지난 대화)", "Search... (agents, projects, #issue, sessions, routines, settings, conversations)")}
        labels={labels}
      />
    </div>
  );
}
