import type {
  OnboardingChannel, OnboardingConnectionStatus, OnboardingGuild,
  OnboardingProviderCheckResponse, OnboardingValidateTokenResponse,
} from "../api/generated/dashboardResponses";
export type { OnboardingResumeState, OnboardingSetupMode } from "../api/generated/dashboardResponses";
import { STORAGE_KEYS } from "../lib/storageKeys";
import {
  readLocalStorageValue,
  removeLocalStorageValue,
  writeLocalStorageValue,
} from "../lib/useLocalStorage";

export type BotInfo = Pick<OnboardingValidateTokenResponse, "valid" | "bot_id" | "bot_name" | "error">;

export type SelectableOnboardingGuild = Omit<OnboardingGuild, "channels"> & {
  channels: Array<OnboardingChannel & { id: string; name: string }>;
};

export interface ProviderBotEntry {
  provider: "claude" | "codex" | "gemini";
  token: string;
  botInfo: BotInfo | null;
}

export interface AgentDef {
  id: string;
  name: string;
  nameEn?: string;
  description: string;
  descriptionEn?: string;
  prompt: string;
  custom?: boolean;
}

export interface ChannelAssignment {
  agentId: string;
  agentName: string;
  recommendedName: string;
  channelId: string;
  channelName: string;
}

type ProviderCheck = Extract<OnboardingProviderCheckResponse, { installed: boolean }>;
export type ProviderStatus = Pick<ProviderCheck, "installed" | "logged_in"> & Partial<Pick<ProviderCheck, "version">>;

type OnboardingDraftLocation = Pick<OnboardingConnectionStatus, "owner_id" | "guild_id">;

export interface OnboardingDraft {
  version: 1;
  updatedAtMs: number;
  step: number;
  providerBots: ProviderBotEntry[];
  commandToken: string;
  notifyToken: string;
  commandBotInfo: BotInfo | null;
  notifyBotInfo: BotInfo | null;
  providerStatuses: Record<string, ProviderStatus>;
  selectedTemplate: string | null;
  agents: AgentDef[];
  customName: string;
  customDesc: string;
  customNameEn: string;
  customDescEn: string;
  expandedAgent: string | null;
  selectedGuild: string;
  channelAssignments: ChannelAssignment[];
  ownerId: string;
  hasExistingSetup: boolean;
  confirmRerunOverwrite: boolean;
}

interface ServerOnboardingDraftBotInfo {
  valid?: boolean;
  bot_id?: string;
  bot_name?: string;
  error?: string;
}

interface ServerOnboardingDraftProviderBot {
  provider?: ProviderBotEntry["provider"];
  token?: string;
  bot_info?: ServerOnboardingDraftBotInfo | null;
}

interface ServerOnboardingDraftAgent {
  id?: string;
  name?: string;
  name_en?: string;
  description?: string;
  description_en?: string;
  prompt?: string;
  custom?: boolean;
}

interface ServerOnboardingDraftChannelAssignment {
  agent_id?: string;
  agent_name?: string;
  recommended_name?: string;
  channel_id?: string;
  channel_name?: string;
}

interface ServerOnboardingDraft {
  version?: number;
  updated_at_ms?: number;
  step?: number;
  provider_bots?: ServerOnboardingDraftProviderBot[];
  command_token?: string;
  notify_token?: string;
  command_bot_info?: ServerOnboardingDraftBotInfo | null;
  notify_bot_info?: ServerOnboardingDraftBotInfo | null;
  provider_statuses?: Record<string, ProviderStatus>;
  selected_template?: string | null;
  agents?: ServerOnboardingDraftAgent[];
  custom_name?: string;
  custom_desc?: string;
  custom_name_en?: string;
  custom_desc_en?: string;
  expanded_agent?: string | null;
  selected_guild?: string;
  channel_assignments?: ServerOnboardingDraftChannelAssignment[];
  owner_id?: string;
  has_existing_setup?: boolean;
  confirm_rerun_overwrite?: boolean;
}


export const ONBOARDING_DRAFT_STORAGE_KEY = STORAGE_KEYS.onboardingDraft;

function normalizeBotInfo(parsed: ServerOnboardingDraftBotInfo | BotInfo | null | undefined): BotInfo | null {
  if (!parsed) return null;
  return {
    valid: Boolean(parsed.valid),
    bot_id: parsed.bot_id ?? undefined,
    bot_name: parsed.bot_name ?? undefined,
    error: parsed.error ?? undefined,
  };
}

function normalizeProviderBots(parsed: Partial<OnboardingDraft>["providerBots"]): ProviderBotEntry[] {
  const bots: ProviderBotEntry[] = [];
  for (const entry of Array.isArray(parsed) ? parsed : []) {
    const provider = entry?.provider ?? "claude";
    if (provider === "claude" || provider === "codex" || provider === "gemini") {
      bots.push({
        provider,
        token: entry?.token ?? "",
        botInfo: normalizeBotInfo(entry?.botInfo),
      });
    }
  }
  return bots.length > 0 ? bots : [{ provider: "claude", token: "", botInfo: null }];
}

type StoredOnboardingDraft = Partial<OnboardingDraft> & {
  commandBots?: ProviderBotEntry[];
  announceToken?: string;
  announceBotInfo?: BotInfo | null;
};

export function normalizeOnboardingDraft(parsed: StoredOnboardingDraft | null | undefined): OnboardingDraft | null {
  if (!parsed || parsed.version !== 1) return null;
  return {
    version: 1,
    updatedAtMs: typeof parsed.updatedAtMs === "number" ? parsed.updatedAtMs : 0,
    step: typeof parsed.step === "number" ? parsed.step : 1,
    providerBots: normalizeProviderBots(parsed.providerBots ?? parsed.commandBots),
    commandToken: parsed.commandToken ?? parsed.announceToken ?? "",
    notifyToken: parsed.notifyToken ?? "",
    commandBotInfo: normalizeBotInfo(parsed.commandBotInfo ?? parsed.announceBotInfo),
    notifyBotInfo: normalizeBotInfo(parsed.notifyBotInfo),
    providerStatuses: parsed.providerStatuses ?? {},
    selectedTemplate: parsed.selectedTemplate ?? null,
    agents: parsed.agents ?? [],
    customName: parsed.customName ?? "",
    customDesc: parsed.customDesc ?? "",
    customNameEn: parsed.customNameEn ?? "",
    customDescEn: parsed.customDescEn ?? "",
    expandedAgent: parsed.expandedAgent ?? null,
    selectedGuild: parsed.selectedGuild ?? "",
    channelAssignments: parsed.channelAssignments ?? [],
    ownerId: parsed.ownerId ?? "",
    hasExistingSetup: Boolean(parsed.hasExistingSetup),
    confirmRerunOverwrite: Boolean(parsed.confirmRerunOverwrite),
  };
}

export function isMeaningfulOnboardingDraft(draft: OnboardingDraft | null | undefined): draft is OnboardingDraft {
  if (!draft) return false;
  return (
    draft.step > 1 ||
    draft.providerBots.some((bot) => Boolean(bot.token.trim())) ||
    Boolean(draft.commandToken.trim()) ||
    Boolean(draft.notifyToken.trim()) ||
    Object.keys(draft.providerStatuses).length > 0 ||
    Boolean(draft.selectedTemplate) ||
    draft.agents.length > 0 ||
    Boolean(draft.customName.trim()) ||
    Boolean(draft.customDesc.trim()) ||
    Boolean(draft.customNameEn.trim()) ||
    Boolean(draft.customDescEn.trim()) ||
    Boolean(draft.expandedAgent) ||
    draft.channelAssignments.length > 0 ||
    draft.confirmRerunOverwrite
  );
}

export function readOnboardingDraft(): OnboardingDraft | null {
  const parsed = readLocalStorageValue<StoredOnboardingDraft | null>(ONBOARDING_DRAFT_STORAGE_KEY, null);
  const draft = normalizeOnboardingDraft(parsed ?? undefined);
  return isMeaningfulOnboardingDraft(draft) ? draft : null;
}

export function writeOnboardingDraft(draft: OnboardingDraft): void {
  writeLocalStorageValue(ONBOARDING_DRAFT_STORAGE_KEY, draft);
}

export function clearOnboardingDraft(): void {
  removeLocalStorageValue(ONBOARDING_DRAFT_STORAGE_KEY);
}

export function serverDraftToLocalDraft(serverDraft: ServerOnboardingDraft | null | undefined): OnboardingDraft | null {
  if (!serverDraft || serverDraft.version !== 1) return null;
  return normalizeOnboardingDraft({
    version: 1,
    updatedAtMs: typeof serverDraft.updated_at_ms === "number" ? serverDraft.updated_at_ms : 0,
    step: typeof serverDraft.step === "number" ? serverDraft.step : 1,
    providerBots:
      Array.isArray(serverDraft.provider_bots) && serverDraft.provider_bots.length > 0
        ? serverDraft.provider_bots.map((entry) => ({
            provider: entry.provider ?? "claude",
            token: entry.token ?? "",
            botInfo: normalizeBotInfo(entry.bot_info),
          }))
        : undefined,
    commandToken: serverDraft.command_token ?? "",
    notifyToken: serverDraft.notify_token ?? "",
    commandBotInfo: normalizeBotInfo(serverDraft.command_bot_info),
    notifyBotInfo: normalizeBotInfo(serverDraft.notify_bot_info),
    providerStatuses: serverDraft.provider_statuses ?? {},
    selectedTemplate: serverDraft.selected_template ?? null,
    agents:
      serverDraft.agents?.map((agent) => ({
        id: agent.id ?? "",
        name: agent.name ?? "",
        nameEn: agent.name_en ?? undefined,
        description: agent.description ?? "",
        descriptionEn: agent.description_en ?? undefined,
        prompt: agent.prompt ?? "",
        custom: agent.custom ?? false,
      })) ?? [],
    customName: serverDraft.custom_name ?? "",
    customDesc: serverDraft.custom_desc ?? "",
    customNameEn: serverDraft.custom_name_en ?? "",
    customDescEn: serverDraft.custom_desc_en ?? "",
    expandedAgent: serverDraft.expanded_agent ?? null,
    selectedGuild: serverDraft.selected_guild ?? "",
    channelAssignments:
      serverDraft.channel_assignments?.map((assignment) => ({
        agentId: assignment.agent_id ?? "",
        agentName: assignment.agent_name ?? "",
        recommendedName: assignment.recommended_name ?? "",
        channelId: assignment.channel_id ?? "",
        channelName: assignment.channel_name ?? "",
      })) ?? [],
    ownerId: serverDraft.owner_id ?? "",
    hasExistingSetup: Boolean(serverDraft.has_existing_setup),
    confirmRerunOverwrite: Boolean(serverDraft.confirm_rerun_overwrite),
  });
}

export function pickPreferredOnboardingDraft(
  localDraft: OnboardingDraft | null,
  serverDraft: OnboardingDraft | null,
): OnboardingDraft | null {
  const meaningfulLocal = isMeaningfulOnboardingDraft(localDraft) ? localDraft : null;
  const meaningfulServer = isMeaningfulOnboardingDraft(serverDraft) ? serverDraft : null;
  if (!meaningfulLocal) return meaningfulServer;
  if (!meaningfulServer) return meaningfulLocal;
  return meaningfulServer.updatedAtMs > meaningfulLocal.updatedAtMs
    ? meaningfulServer
    : meaningfulLocal;
}

export function restoreServerDraftTokens(
  serverDraft: OnboardingDraft,
  localDraft: OnboardingDraft | null,
  statusData: OnboardingDraftLocation,
): OnboardingDraft {
  const restored: OnboardingDraft = {
    ...serverDraft,
    providerBots: serverDraft.providerBots.map((bot) => ({ ...bot })),
  };

  if (statusData.owner_id && !restored.ownerId) {
    restored.ownerId = statusData.owner_id;
  }
  if (statusData.guild_id && !restored.selectedGuild) {
    restored.selectedGuild = statusData.guild_id;
  }

  // Local raw tokens are the authoritative source for a redacted server draft.
  if (localDraft) {
    restored.providerBots = restored.providerBots.map((bot, idx) => {
      const localBot = localDraft.providerBots[idx];
      return !bot.token && localBot?.token ? { ...bot, token: localBot.token } : bot;
    });
    for (let idx = restored.providerBots.length; idx < localDraft.providerBots.length; idx += 1) {
      const localBot = localDraft.providerBots[idx];
      if (localBot?.token) {
        restored.providerBots = [...restored.providerBots, { ...localBot }];
      }
    }
    if (!restored.commandToken && localDraft.commandToken) {
      restored.commandToken = localDraft.commandToken;
    }
    if (!restored.notifyToken && localDraft.notifyToken) {
      restored.notifyToken = localDraft.notifyToken;
    }
  }

  return restored;
}
