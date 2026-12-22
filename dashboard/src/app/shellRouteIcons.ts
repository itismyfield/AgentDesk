import { BarChart3, Bot, Calendar, CalendarClock, CheckCircle2, FolderKanban, Home, Inbox, SlidersHorizontal, Users, type LucideIcon } from "lucide-react";
import type { AppRouteId } from "./routes";

const ROUTE_ICONS: Record<AppRouteId, LucideIcon> = {
  home: Home,
  decisions: Inbox,
  "my-tasks": CheckCircle2,
  calendar: Calendar,
  projects: FolderKanban,
  agents: Bot,
  members: Users,
  routines: CalendarClock,
  stats: BarChart3,
  settings: SlidersHorizontal,
};

export const iconForRoute = (routeId: AppRouteId): LucideIcon => ROUTE_ICONS[routeId];
