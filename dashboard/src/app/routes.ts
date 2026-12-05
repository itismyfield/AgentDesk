export type AppSectionId = "workspace" | "system";

export type AppRouteId =
  | "home"
  | "campaigns"
  | "agents"
  | "routines"
  | "audit"
  | "stats"
  | "release-notes"
  | "settings";

export interface AppRouteEntry {
  id: AppRouteId;
  path: string;
  aliases?: string[];
  section: AppSectionId;
  labelKo: string;
  labelEn: string;
  descriptionKo: string;
  descriptionEn: string;
  /** Alt+key jump; menu routes only. */
  shortcutKey?: string;
  /** Still reachable by URL, but left out of the rail, tab bar, palette and shortcuts. */
  hiddenFromMenu?: boolean;
}

// Array order is the rail order; the "system" section sits below a divider.
export const APP_ROUTES: AppRouteEntry[] = [
  {
    id: "home",
    path: "/home",
    aliases: ["/dashboard"],
    section: "workspace",
    labelKo: "홈",
    labelEn: "Home",
    descriptionKo: "지금 일하는 에이전트와 확인할 일을 한눈에 봐요.",
    descriptionEn: "See who is working and what needs your attention.",
    shortcutKey: "1",
  },
  {
    id: "campaigns",
    path: "/campaigns",
    section: "workspace",
    labelKo: "캠페인",
    labelEn: "Campaigns",
    descriptionKo: "작업 흐름과 대기열, 자동 진행을 관리해요.",
    descriptionEn: "Manage task flow, the queue and auto-run.",
    shortcutKey: "2",
  },
  {
    id: "agents",
    path: "/agents",
    section: "workspace",
    labelKo: "에이전트",
    labelEn: "Agents",
    descriptionKo: "에이전트와 스킬, 연결 세션을 관리해요.",
    descriptionEn: "Manage agents, skills, and sessions.",
    shortcutKey: "3",
  },
  {
    id: "routines",
    path: "/routines",
    section: "workspace",
    labelKo: "루틴",
    labelEn: "Routines",
    descriptionKo: "예약된 자동 작업과 최근 결과를 봐요.",
    descriptionEn: "Review scheduled jobs and their latest results.",
    shortcutKey: "4",
  },
  {
    id: "audit",
    path: "/audit",
    section: "workspace",
    labelKo: "감사",
    labelEn: "Audit",
    descriptionKo: "에이전트가 받은 시스템 프롬프트와 메멘토 앵커를 봐요.",
    descriptionEn: "Review the system prompts and Memento anchors agents received.",
    shortcutKey: "5",
  },
  {
    id: "stats",
    path: "/stats",
    aliases: ["/pulse"],
    section: "workspace",
    labelKo: "통계",
    labelEn: "Stats",
    descriptionKo: "토큰 사용량과 비용을 기간별로 봐요.",
    descriptionEn: "Review token usage and cost by period.",
    shortcutKey: "6",
  },
  {
    id: "release-notes",
    path: "/release-notes",
    section: "workspace",
    labelKo: "릴리스 노트",
    labelEn: "Release notes",
    descriptionKo: "AgentDesk에서 요즘 바뀐 것을 하루 한 번 정리해 봐요.",
    descriptionEn: "Read a daily summary of what changed in AgentDesk.",
    shortcutKey: "7",
  },
  {
    id: "settings",
    path: "/settings",
    section: "system",
    labelKo: "설정",
    labelEn: "Settings",
    descriptionKo: "서버·런타임 설정과 연결 상태를 봐요.",
    descriptionEn: "Review server and runtime settings and connection status.",
    shortcutKey: "9",
  },
];

// Removed pages keep their old URLs working. The ops page now lives in the settings catalog's connections category.
export const LEGACY_ROUTE_REDIRECTS: Array<{ path: string; to: string }> = [
  { path: "/kanban", to: "/campaigns?tab=queue" },
  { path: "/meetings", to: "/agents?tab=skills" },
  { path: "/achievements", to: "/stats" },
  { path: "/voice", to: "/home" },
  { path: "/ops", to: "/settings?category=connections" },
  { path: "/control", to: "/settings?category=connections" },
];

/** Routes shown in the rail, tab bar, palette and shortcut help. */
export const PRIMARY_ROUTES = APP_ROUTES.filter((route) => !route.hiddenFromMenu);

export const DEFAULT_ROUTE_PATH = "/home";

export function normalizeRoutePath(pathname: string): string {
  if (!pathname || pathname === "/") return "/";
  return pathname.replace(/\/+$/, "");
}

export function findRouteByPath(pathname: string): AppRouteEntry | null {
  const normalizedPath = normalizeRoutePath(pathname);
  return (
    APP_ROUTES.find(
      (route) =>
        route.path === normalizedPath ||
        normalizedPath.startsWith(`${route.path}/`) ||
        route.aliases?.includes(normalizedPath),
    ) ?? null
  );
}
