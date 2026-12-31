import type * as Wire from "../api/generated/dashboardResponses";
import type {
  OnboardingChannel, OnboardingConnectionStatus, OnboardingGuild,
  OnboardingProviderCheckResponse, OnboardingValidateTokenResponse,
} from "../api/generated/dashboardResponses";
export type { OnboardingResumeState, OnboardingSetupMode } from "../api/generated/dashboardResponses";
import { STORAGE_KEYS } from "../lib/storageKeys";
import { BOT_PROVIDERS, type BotProvider } from "./onboarding/providerConfig";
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
  provider: BotProvider;
  token: string;
  botInfo: BotInfo | null;
}

export type AgentKind = Wire.OnboardingAgentKind;

export interface AgentDef {
  id: string;
  name: string;
  nameEn?: string;
  description: string;
  descriptionEn?: string;
  prompt: string;
  custom?: boolean;
  kind?: AgentKind;
  secretaryAnswers?: (string | null)[] | null;
}

export interface ChannelAssignment {
  agentId: string;
  agentName: string;
  recommendedName: string;
  channelId: string;
  channelName: string;
}

type ProviderCheck = Extract<OnboardingProviderCheckResponse, { installed: boolean }>;
export type ProviderStatus = Pick<ProviderCheck, "installed" | "logged_in"> & Partial<Pick<ProviderCheck, "version" | "install" | "login" | "failure_kind">>;

type OnboardingDraftLocation = Pick<OnboardingConnectionStatus, "owner_id" | "guild_id">;

export interface OnboardingDraft {
  version: 1;
  updatedAtMs: number;
  step: number;
  engine: string | null;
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

type ServerOnboardingDraft = Partial<Omit<Wire.OnboardingDraft, "provider_bots" | "agents" | "channel_assignments">> & {
  provider_bots?: Partial<Wire.OnboardingDraftProviderBot>[];
  agents?: Partial<Wire.OnboardingDraftAgent>[];
  channel_assignments?: Partial<Wire.OnboardingDraftChannelAssignment>[];
};

export const ONBOARDING_DRAFT_STORAGE_KEY = STORAGE_KEYS.onboardingDraft;

function normalizeBotInfo(parsed: Wire.OnboardingDraftBotInfo | BotInfo | null | undefined): BotInfo | null {
  if (!parsed) return null;
  return {
    valid: Boolean(parsed.valid),
    bot_id: parsed.bot_id ?? undefined,
    bot_name: parsed.bot_name ?? undefined,
    error: parsed.error ?? undefined,
  };
}

const isBotProvider = (provider: string): provider is BotProvider =>
  BOT_PROVIDERS.some((supported) => supported === provider);

function normalizeProviderBots(parsed: Partial<OnboardingDraft>["providerBots"]): ProviderBotEntry[] {
  const bots: ProviderBotEntry[] = [];
  for (const entry of Array.isArray(parsed) ? parsed : []) {
    const provider = entry?.provider ?? "claude";
    if (isBotProvider(provider)) {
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
  dismissed?: boolean;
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
    engine: typeof parsed.engine === "string" ? parsed.engine : null,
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
    draft.providerBots.length > 1 ||
    draft.providerBots.some((bot) => bot.provider !== "claude" || Boolean(bot.token.trim())) ||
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

function storedDraft() {
  return readLocalStorageValue<StoredOnboardingDraft | null>(ONBOARDING_DRAFT_STORAGE_KEY, null, { warnOnInvalid: false });
}

export function onboardingDismissed(): boolean {
  const draft = storedDraft();
  return draft?.version === 1 && draft.dismissed === true;
}

export function readOnboardingDraft(): OnboardingDraft | null {
  const draft = normalizeOnboardingDraft(storedDraft());
  return isMeaningfulOnboardingDraft(draft) ? redactDraft(draft) : null;
}

function redactDraft(draft: OnboardingDraft): OnboardingDraft {
  return {
    ...draft, providerBots: draft.providerBots.map(({ provider }) => ({ provider, token: "", botInfo: null })),
    commandToken: "", notifyToken: "", commandBotInfo: null, notifyBotInfo: null, providerStatuses: {}, confirmRerunOverwrite: false,
  };
}

export function writeOnboardingDraft(draft: OnboardingDraft | null, dismissed = onboardingDismissed()): void {
  if (!draft && !dismissed) return clearOnboardingDraft();
  writeLocalStorageValue(ONBOARDING_DRAFT_STORAGE_KEY, {
    ...(draft ? redactDraft(draft) : { version: 1 }),
    dismissed,
  });
}

export function dismissOnboarding(): void {
  writeOnboardingDraft(readOnboardingDraft(), true);
}

export function clearOnboardingDraft(): void {
  removeLocalStorageValue(ONBOARDING_DRAFT_STORAGE_KEY);
}

export function agentToServerDraft(agent: AgentDef): Wire.OnboardingDraftAgent {
  return {
    id: agent.id,
    name: agent.name,
    name_en: agent.nameEn ?? null,
    description: agent.description,
    description_en: agent.descriptionEn ?? null,
    prompt: agent.prompt,
    custom: Boolean(agent.custom),
    ...(agent.kind ? { kind: agent.kind } : {}),
    ...(agent.secretaryAnswers ? { secretary_answers: agent.secretaryAnswers } : {}),
  };
}

export function serverDraftToLocalDraft(serverDraft: ServerOnboardingDraft | null | undefined): OnboardingDraft | null {
  if (!serverDraft || serverDraft.version !== 1) return null;
  return normalizeOnboardingDraft({
    version: 1,
    updatedAtMs: typeof serverDraft.updated_at_ms === "number" ? serverDraft.updated_at_ms : 0,
    step: typeof serverDraft.step === "number" ? serverDraft.step : 1,
    providerBots:
      Array.isArray(serverDraft.provider_bots) && serverDraft.provider_bots.length > 0
        ? serverDraft.provider_bots.flatMap((entry) => {
            const provider = entry.provider ?? "claude";
            return isBotProvider(provider)
              ? [{ provider, token: entry.token ?? "", botInfo: normalizeBotInfo(entry.bot_info) }]
              : [];
          })
        : undefined,
    commandToken: serverDraft.command_token ?? "",
    notifyToken: serverDraft.notify_token ?? "",
    commandBotInfo: normalizeBotInfo(serverDraft.command_bot_info),
    notifyBotInfo: normalizeBotInfo(serverDraft.notify_bot_info),
    providerStatuses: serverDraft.provider_statuses ?? {},
    engine: serverDraft.engine,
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
        ...(agent.kind ? { kind: agent.kind } : {}),
        ...(agent.secretary_answers ? { secretaryAnswers: agent.secretary_answers } : {}),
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

export const discordChannelName = (name: string) => name
  .replace(/\p{P}/gu, (ch) => ch === "-" || ch === "_" ? ch : "")
  .trim().replace(/\s+/g, "-").toLowerCase();

export function restoreServerDraftLocation(
  serverDraft: OnboardingDraft,
  statusData: OnboardingDraftLocation & Partial<Pick<OnboardingConnectionStatus, "agents">>,
  state?: Wire.OnboardingCompletionState | null,
): OnboardingDraft {
  const restored: OnboardingDraft = {
    ...serverDraft,
    providerBots: serverDraft.providerBots.map((bot) => ({ ...bot })),
  };

  if (statusData.owner_id && !restored.ownerId) {
    restored.ownerId = statusData.owner_id;
  }
  if (!restored.selectedGuild) restored.selectedGuild = state?.guild_id || statusData.guild_id || "";
  const matchingPlan = state && state.guild_id === restored.selectedGuild &&
    state.provider === restored.providerBots[0]?.provider ? state : null;
  restored.channelAssignments = restored.channelAssignments.map((assignment) => {
    if (assignment.channelId || !restored.agents.some((a) => a.id === assignment.agentId)) return assignment;
    const saved = matchingPlan?.channels.find((c) =>
      c.role_id === assignment.agentId && discordChannelName(c.requested_channel_name) === discordChannelName(assignment.channelName));
    if (saved && saved.channel_id) return { ...assignment, channelId: saved.channel_id };
    if (state?.partial_apply || statusData.guild_id !== restored.selectedGuild ||
        restored.channelAssignments.filter((a) => a.agentId === assignment.agentId).length !== 1) return assignment;
    const actual = statusData.agents?.find((a) => a.agent_id === assignment.agentId);
    return actual?.channel_id ? { ...assignment, channelId: actual.channel_id } : assignment;
  });
  return restored;
}
