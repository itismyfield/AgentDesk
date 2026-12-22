export type AppSectionId = "personal" | "projects" | "operate" | "system";

export type AppRouteId =
  | "home"
  | "decisions"
  | "my-tasks"
  | "calendar"
  | "projects"
  | "agents"
  | "members"
  | "routines"
  | "stats"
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
}

export const APP_ROUTES: AppRouteEntry[] = [
  {
    id: "home",
    path: "/home",
    aliases: ["/dashboard"],
    section: "personal",
    labelKo: "홈",
    labelEn: "Home",
    descriptionKo: "지금 일하는 에이전트와 확인할 일을 봐요.",
    descriptionEn: "See who is working and what needs you.",
    shortcutKey: "1",
  },
  {
    id: "decisions",
    path: "/decisions",
    section: "personal",
    labelKo: "결정",
    labelEn: "Decisions",
    descriptionKo: "내 선택을 기다리는 일이에요.",
    descriptionEn: "Choices waiting for you.",
    shortcutKey: "2",
  },
  {
    id: "my-tasks",
    path: "/my-tasks",
    section: "personal",
    labelKo: "내 작업",
    labelEn: "My tasks",
    descriptionKo: "내 할 일을 미리알림과 함께 봐요.",
    descriptionEn: "Your to-dos, together with Reminders.",
    shortcutKey: "3",
  },
  {
    id: "calendar",
    path: "/calendar",
    section: "personal",
    labelKo: "캘린더",
    labelEn: "Calendar",
    descriptionKo: "날짜별로 있었던 일을 봐요.",
    descriptionEn: "Look back at what happened each day.",
    shortcutKey: "4",
  },
  {
    id: "projects",
    path: "/projects",
    section: "projects",
    labelKo: "프로젝트",
    labelEn: "Projects",
    descriptionKo: "프로젝트마다 작업과 절차를 봐요.",
    descriptionEn: "Tasks and procedure for each project.",
    shortcutKey: "5",
  },
  {
    id: "agents",
    path: "/agents",
    section: "operate",
    labelKo: "에이전트",
    labelEn: "Agents",
    descriptionKo: "에이전트와 스킬, 연결 세션을 관리해요.",
    descriptionEn: "Manage agents, skills, and sessions.",
    shortcutKey: "6",
  },
  {
    id: "members",
    path: "/members",
    section: "operate",
    labelKo: "멤버",
    labelEn: "Members",
    descriptionKo: "이 대시보드를 함께 쓰는 사람이에요.",
    descriptionEn: "People who use this dashboard.",
  },
  {
    id: "routines",
    path: "/routines",
    section: "operate",
    labelKo: "루틴",
    labelEn: "Routines",
    descriptionKo: "예약된 자동 작업과 최근 결과를 봐요.",
    descriptionEn: "Scheduled jobs and their latest results.",
    shortcutKey: "7",
  },
  {
    id: "stats",
    path: "/stats",
    aliases: ["/pulse"],
    section: "operate",
    labelKo: "통계",
    labelEn: "Stats",
    descriptionKo: "토큰 사용량과 비용을 기간별로 봐요.",
    descriptionEn: "Token usage and cost by period.",
    shortcutKey: "8",
  },
  {
    id: "settings",
    path: "/settings",
    section: "system",
    labelKo: "설정",
    labelEn: "Settings",
    descriptionKo: "서버·런타임 설정과 연결 상태를 봐요.",
    descriptionEn: "Server and runtime settings and connections.",
    shortcutKey: "9",
  },
];

export const LEGACY_ROUTE_REDIRECTS: Array<{ path: string; to: string }> = [
  { path: "/meetings", to: "/agents?tab=skills" },
  { path: "/achievements", to: "/stats" },
  { path: "/voice", to: "/home" },
  { path: "/ops", to: "/settings?category=connections" },
  { path: "/control", to: "/settings?category=connections" },
  { path: "/campaigns", to: "/projects" },
  { path: "/audit", to: "/agents/prompts" },
  { path: "/release-notes", to: "/calendar" },
];

export function legacyRedirectTarget(to: string, search: string): string {
  if (!search || search === "?") return to;
  return to.includes("?") ? to : `${to}${search}`;
}

/** Routes shown in the rail, tab bar, palette and shortcut help. */
export const PRIMARY_ROUTES = APP_ROUTES;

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
