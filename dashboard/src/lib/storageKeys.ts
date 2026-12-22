export type DashboardThemePreference = "dark" | "light";
export type DashboardAccentId = "indigo" | "violet" | "amber" | "rose" | "cyan" | "lime";

export const STORAGE_KEYS = {
  language: "climpire.language",
  languageUserSet: "climpire.language.user_set",
  theme: "agentdesk.theme",
  accent: "agentdesk.accent",
  sidebarCollapsed: "agentdesk.sidebar.collapsed",
  fsmDraft: "agentdesk.fsm.v2",
  dashboardBottleneckThresholds: "agentdesk:dashboard:bottleneck-thresholds",
  dashboardActiveTab: "agentdesk.dashboard.active-tab",
  dashboardActiveCampaign: "agentdesk.dashboard.active-campaign",
  dashboardWorkspace: "agentdesk.dashboard.workspace",
  onboardingDraft: "agentdesk.onboarding.draft.v1",
} as const;
