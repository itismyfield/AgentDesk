export {
  getSession,
  getCachedAgents,
  getAgents,
  getAgent,
  createAgent,
  updateAgent,
  deleteAgent,
  setupAgent,
  duplicateAgent,
  getAuditLogs,
  getSettings,
  saveSettings,
  getSettingsConfig,
  patchSettingsConfig,
  getStats,
  getDispatchedSessions,
  assignDispatchedSession,
  getAgentCron,
  getAgentDispatchedSessions,
  getAgentTurn,
  getAgentTranscripts,
  getAgentSkills,
  getSkillRanking,
  getHealthDetail,
  getPromptManifestRetention,
  getTokenAnalytics,
  getCachedTokenAnalytics,
  getCachedSkillRanking,
  getDiscordBindings,
  getDiscordChannelInfo,
  getCronJobs,
  getGitHubIssues,
  closeGitHubIssue,
  getCachedGitHubRepos,
  getGitHubRepos,
  getSkillCatalog,
  getCachedSkillCatalog,
  getRuntimeConfig,
  patchRuntimeConfig,
  getOperatorConnectors,
  getAgentTimeline,
  onApiError,
  ApiRequestError,

  // #2050 P3 finding 16 — surface helpers some components were importing
  // from "../api/client" directly. Re-exporting here lets the dashboard
  // converge on a single import path.
  getHomeKpiTrends,
  getRoutines,
  getRoutineRuns,
  getRoutineMetrics,
  pauseRoutine,
  resumeRoutine,
} from "./client";
export type { RoutingDecisionTrace } from "../types/routingDecision";
export type {
  CronJob,
  CronSchedule,
  CronJobState,
  AgentTurnToolEvent,
  AgentTurnState,
  SessionTranscriptEventKind,
  SessionTranscriptEvent,
  SessionTranscript,
  AgentSkill,
  AgentSkillsResponse,
  AuditLogEntry,
  SkillRankingOverallRow,
  SkillRankingByAgentRow,
  SkillRankingResponse,
  DiscordBinding,
  DiscordChannelInfo,
  CronJobGlobal,
  GitHubIssue,
  GitHubIssuesResponse,
  GitHubRepoOption,
  GitHubReposResponse,
  CachedApiSnapshot,
  AgentSetupRequest,
  AgentSetupResponse,
  DuplicateAgentRequest,
  RuntimeConfigMap,
  RuntimeConfigResponse,
  RuntimeConfigValue,
  OperatorConnectorState,
  OperatorConnectorStatus,
  OperatorConnectorsResponse,
  HealthResponse,
  HealthProviderStatus,
  PromptManifestRetentionStatus,
  TokenAnalyticsResponse,
  TimelineEvent,

  // #2050 P3 finding 16 — type companions to getHomeKpiTrends.
  HomeKpiTrendsResponse,
  HomeKpiSeries,
  HomeKpiRateLimit,
  HomeKpiRateLimitProvider,
  RoutineRecord,
  RoutineRunRecord,
  RoutineStatus,
  RoutineLifecycleResult,
  RoutineMetrics,
} from "./client";
export {
  getProviderAuthProfiles,
  startProviderAuthLogin,
  completeProviderAuthLogin,
  removeProviderAuthProfile,
  setProviderAuthPrimaryProfile,
} from "./providers";

// ── Error type guard ──
// #2050 P2 finding 9 — defer to the real ApiRequestError class. The previous
// guard tested for a `code` field the thrown Error never had, so it was dead
// code. Now treats `instanceof ApiRequestError` *or* any error-like with a
// `string` code as a match (the latter for HMR-boundary safety).
import { ApiRequestError as ApiRequestErrorClass } from "./client";
export function isApiRequestError(e: unknown): e is ApiRequestErrorClass {
  if (e instanceof ApiRequestErrorClass) return true;
  return (
    typeof e === "object" &&
    e !== null &&
    "code" in e &&
    typeof (e as { code: unknown }).code === "string"
  );
}
