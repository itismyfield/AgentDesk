import { useCallback, useRef, type Dispatch, type SetStateAction } from "react";
import {
  clearOnboardingDraft,
  type AgentDef,
  type AgentKind,
  type BotInfo,
  type ChannelAssignment,
  type ProviderBotEntry,
  type OnboardingResumeState,
  type ProviderStatus,
  type SelectableOnboardingGuild,
} from "../onboardingDraft";
import { ApiRequestError, request, requestOnboardingCompleteWithErrorBody } from "../../api/httpClient";
import { readSecretaryAnswers, writeSecretaryAnswers } from "./secretaryAnswers";
import { TEMPLATES } from "./templates";
import type { CompletionChecklistItem } from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;
type Setter<T> = Dispatch<SetStateAction<T>>;

// Provider probes, prompt generation and Discord setup run server-side for a long time.
const ONBOARDING_ACTION_TIMEOUT_MS = 5 * 60_000;

function postOptions(body: unknown) {
  return {
    method: "POST",
    body: JSON.stringify(body),
    timeoutMs: ONBOARDING_ACTION_TIMEOUT_MS,
    suppressErrorToast: true,
  };
}

export const ONBOARDING_INVITE_PERMISSIONS = {
  provider: (2048 + 65536 + 8192 + 17179869184 + 274877906944).toString(),
  command: "8",
  notify: "2048",
};

export const makeOnboardingInviteUrl = (botId: string, permissions: string) =>
  `https://discord.com/oauth2/authorize?client_id=${botId}&scope=bot&permissions=${permissions}`;

interface UseOnboardingWizardActionsArgs {
  agents: AgentDef[];
  commandToken: string;
  channelAssignments: ChannelAssignment[];
  providerBots: ProviderBotEntry[];
  completionReady: boolean;
  confirmRerunOverwrite: boolean;
  customDesc: string;
  customDescEn: string;
  customName: string;
  customNameEn: string;
  hasExistingSetup: boolean;
  notifyToken: string;
  onComplete: () => void;
  ownerId: string;
  primaryProvider: string;
  selectedGuild: string;
  selectedTemplate: string | null;
  setAgents: Setter<AgentDef[]>;
  setCommandBotInfo: Setter<BotInfo | null>;
  setChannelAssignments: Setter<ChannelAssignment[]>;
  setCheckingProviders: Setter<boolean>;
  setProviderBots: Setter<ProviderBotEntry[]>;
  setCompleting: Setter<boolean>;
  setCompletionChecklist: Setter<CompletionChecklistItem[] | null>;
  setCustomDesc: Setter<string>;
  setCustomDescEn: Setter<string>;
  setCustomName: Setter<string>;
  setCustomNameEn: Setter<string>;
  setDraftNoticeVisible: Setter<boolean>;
  setError: Setter<string>;
  setExpandedAgent: Setter<string | null>;
  setGeneratingPrompt: Setter<boolean>;
  setGuilds: Setter<SelectableOnboardingGuild[]>;
  setNotifyBotInfo: Setter<BotInfo | null>;
  setProviderStatuses: Setter<Record<string, ProviderStatus>>;
  setResumeState: Setter<OnboardingResumeState>;
  setSelectedGuild: Setter<string>;
  setSelectedTemplate: Setter<string | null>;
  setValidating: Setter<boolean>;
  tr: Tr;
}

export function useOnboardingWizardActions({
  agents,
  commandToken,
  channelAssignments,
  providerBots,
  completionReady,
  confirmRerunOverwrite,
  customDesc,
  customDescEn,
  customName,
  customNameEn,
  hasExistingSetup,
  notifyToken,
  onComplete,
  ownerId,
  primaryProvider,
  selectedGuild,
  selectedTemplate,
  setAgents,
  setCommandBotInfo,
  setChannelAssignments,
  setCheckingProviders,
  setProviderBots,
  setCompleting,
  setCompletionChecklist,
  setCustomDesc,
  setCustomDescEn,
  setCustomName,
  setCustomNameEn,
  setDraftNoticeVisible,
  setError,
  setExpandedAgent,
  setGeneratingPrompt,
  setGuilds,
  setNotifyBotInfo,
  setProviderStatuses,
  setResumeState,
  setSelectedGuild,
  setSelectedTemplate,
  setValidating,
  tr,
}: UseOnboardingWizardActionsArgs) {
  const validateBotToken = useCallback(async (token: string): Promise<BotInfo> => {
    return request("/api/onboarding/validate-token", postOptions({ token }), "OnboardingValidateTokenResponse");
  }, []);

  const validateStep1 = useCallback(async () => {
    setValidating(true);
    setError("");
    try {
      for (let i = 0; i < providerBots.length; i += 1) {
        const trimmedToken = providerBots[i].token?.trim() || "";
        if (!trimmedToken) {
          setError(
            tr(
              `프로바이더 봇 ${i + 1}의 토큰을 넣어 주세요.`,
              `Enter token for Provider Bot ${i + 1}.`,
            ),
          );
          return;
        }
        const info = await validateBotToken(trimmedToken);
        setProviderBots((prev) => {
          const copy = [...prev];
          copy[i] = { ...copy[i], botInfo: info };
          return copy;
        });
        if (!info.valid) {
          setError(
            tr(
              `프로바이더 봇 ${i + 1}의 토큰이 맞지 않아요.`,
              `Provider Bot ${i + 1} token is invalid.`,
            ),
          );
          return;
        }
      }

      const trimmedCommandToken = commandToken?.trim() || "";
      if (!trimmedCommandToken) {
        setError(tr("커맨드 봇 토큰을 넣어 주세요.", "Enter command bot token."));
        return;
      }
      const commandInfo = await validateBotToken(trimmedCommandToken);
      setCommandBotInfo(commandInfo);
      if (!commandInfo.valid) {
        setError(tr("커맨드 봇 토큰이 맞지 않아요.", "Command bot token is invalid."));
        return;
      }

      const trimmedNotifyToken = notifyToken?.trim() || "";
      if (trimmedNotifyToken) {
        const notifyInfo = await validateBotToken(trimmedNotifyToken);
        setNotifyBotInfo(notifyInfo);
        if (!notifyInfo.valid) {
          setError(tr("알림 봇 토큰이 맞지 않아요.", "Notification bot token is invalid."));
        }
      }
    } catch {
      setError(tr("토큰을 확인하지 못했어요. 잠시 뒤 다시 시도해 주세요.", "Validation failed"));
    } finally {
      setValidating(false);
    }
  }, [
    commandToken,
    providerBots,
    notifyToken,
    setCommandBotInfo,
    setProviderBots,
    setError,
    setNotifyBotInfo,
    setValidating,
    tr,
    validateBotToken,
  ]);

  const checkProviders = useCallback(async () => {
    setCheckingProviders(true);
    const providers = [...new Set(providerBots.map((bot) => bot.provider))];
    const statuses: Record<string, ProviderStatus> = {};
    for (const provider of providers) {
      try {
        const result = await request("/api/onboarding/check-provider", postOptions({ provider }), "OnboardingProviderCheckResponse");
        statuses[provider] = "installed" in result ? result : { installed: false, logged_in: false };
      } catch {
        statuses[provider] = { installed: false, logged_in: false };
      }
    }
    setProviderStatuses(statuses);
    setCheckingProviders(false);
  }, [providerBots, setCheckingProviders, setProviderStatuses]);

  const fetchChannels = useCallback(async () => {
    const token = commandToken.trim() || providerBots[0]?.token.trim();
    if (!token) return;
    try {
      const data = await request("/api/onboarding/channels", postOptions({ token }), "OnboardingChannelsResponse");
      const guilds = (data.guilds ?? []).filter((guild) => guild.id && guild.name).map((guild) => ({
        ...guild,
        channels: guild.channels.filter((channel): channel is SelectableOnboardingGuild["channels"][number] =>
          Boolean(channel.id && channel.name)),
      }));
      setGuilds(guilds);
      if (guilds.length === 1) setSelectedGuild(guilds[0].id);
    } catch {
      setError(tr("채널 목록을 불러오지 못했어요.", "Failed to fetch channels"));
    }
  }, [commandToken, providerBots, setError, setGuilds, setSelectedGuild, tr]);

  const selectTemplate = useCallback(
    (key: string) => {
      const template = TEMPLATES.find((item) => item.key === key);
      if (!template) return;
      setSelectedTemplate(key);
      setAgents(template.agents.map((agent) => ({ ...agent, custom: false })));
    },
    [setAgents, setSelectedTemplate],
  );

  const addCustomAgent = useCallback(() => {
    if (!customName.trim()) return;
    const name = customName.trim();
    const desc = customDesc.trim();
    const nameEn = customNameEn.trim() || name;
    const descEn = customDescEn.trim() || desc || nameEn;
    const id =
      name
        .toLowerCase()
        .replace(/[^a-z0-9]/g, "-")
        .replace(/-+/g, "-")
        .replace(/^-|-$/g, "") || `agent-${agents.length + 1}`;
    const prompt = `당신은 ${name}입니다. ${
      desc || `${name}의 역할을 수행합니다`
    }.\n\n## 소통 원칙\n- 한국어로 소통합니다\n- 간결하고 명확하게 답변합니다\n- 필요시 확인 질문을 합니다`;
    setAgents((prev) => [
      ...prev,
      { id, name, nameEn, description: desc, descriptionEn: descEn, prompt, custom: true },
    ]);
    setExpandedAgent(id);
    setCustomName("");
    setCustomDesc("");
    setCustomNameEn("");
    setCustomDescEn("");
  }, [
    agents.length,
    customDesc,
    customDescEn,
    customName,
    customNameEn,
    setAgents,
    setCustomDesc,
    setCustomDescEn,
    setCustomName,
    setCustomNameEn,
    setExpandedAgent,
  ]);

  const removeAgent = useCallback(
    (id: string) => {
      setAgents((prev) => prev.filter((agent) => agent.id !== id));
    },
    [setAgents],
  );

  const latestKind = useRef<Record<string, AgentKind | undefined>>({});
  const chooseAgentKind = useCallback(
    async (agentId: string, kind: AgentKind | undefined) => {
      latestKind.current[agentId] = kind;
      let savedPrompt = "";
      if (kind === "secretary") {
        try {
          const { agent } = await request(`/api/agents/${encodeURIComponent(agentId)}`, { suppressErrorToast: true }, "AgentResponse");
          savedPrompt = agent.prompt_content ?? "";
        } catch (error) {
          if (latestKind.current[agentId] !== kind) return;
          if (!(error instanceof ApiRequestError && error.status === 404)) {
            return setError(tr("저장한 비서 응대 설정을 불러오지 못했어요. 다시 골라 주세요.", "Could not load the saved secretary settings. Choose again."));
          }
        }
      }
      if (latestKind.current[agentId] !== kind) return;
      const saved = readSecretaryAnswers(savedPrompt);
      setAgents((prev) => prev.map((item) => (item.id === agentId
        ? { ...item, kind, prompt: saved ? writeSecretaryAnswers(item.prompt, saved.answers) : savedPrompt } : item)));
    },
    [setAgents, setError, tr],
  );

  const generateAiPrompt = useCallback(
    async (agentId: string) => {
      const agent = agents.find((item) => item.id === agentId);
      if (!agent) return;
      setGeneratingPrompt(true);
      try {
        const data = await request("/api/onboarding/generate-prompt", postOptions({
          name: agent.name,
          description: agent.description,
          provider: primaryProvider,
        }), "OnboardingPromptResponse");
        if (data.prompt) {
          setAgents((prev) =>
            prev.map((item) => (item.id === agentId
              ? { ...item, prompt: writeSecretaryAnswers(data.prompt ?? item.prompt, readSecretaryAnswers(item.prompt)?.answers) } : item)),
          );
        }
      } catch {
        setError(tr("프롬프트 초안을 만들지 못했어요.", "Failed to generate prompt"));
      }
      setGeneratingPrompt(false);
    },
    [agents, primaryProvider, setAgents, setError, setGeneratingPrompt, tr],
  );

  const handleComplete = useCallback(async () => {
    if (!completionReady) {
      setError(
        tr(
          "‘확인할 것’에 남은 항목을 먼저 끝내 주세요.",
          "Resolve the failed checklist items before completing setup.",
        ),
      );
      return;
    }

    setCompleting(true);
    setCompletionChecklist(null);
    setError("");
    try {
      const data = await requestOnboardingCompleteWithErrorBody(postOptions({
        token: providerBots[0]?.token.trim() || "",
        command_token: commandToken.trim() || null,
        notify_token: notifyToken.trim() || null,
        provider_token_2: providerBots.length > 1 ? providerBots[1].token.trim() || null : null,
        provider_provider_2: providerBots.length > 1 ? providerBots[1].provider : null,
        guild_id: selectedGuild,
        owner_id: ownerId || null,
        provider: primaryProvider,
        template: selectedTemplate || null,
        rerun_policy: hasExistingSetup && confirmRerunOverwrite ? "replace_existing" : "reuse_existing",
        channels: channelAssignments.map((assignment) => ({
          channel_id: assignment.channelId || assignment.channelName,
          channel_name: assignment.channelName,
          role_id: assignment.agentId,
          description: agents.find((agent) => agent.id === assignment.agentId)?.description || null,
          system_prompt: agents.find((agent) => agent.id === assignment.agentId)?.prompt || null,
          kind: agents.find((agent) => agent.id === assignment.agentId)?.kind,
        })),
      }));
      if (data.ok) {
        setResumeState("none");
        clearOnboardingDraft();
        if (Array.isArray(data.checklist)) {
          setDraftNoticeVisible(false);
          setCompletionChecklist(data.checklist);
        } else {
          onComplete();
        }
      } else {
        const retryHint =
          data.partial_apply || data.completion_state?.partial_apply
            ? tr(
                "일부만 적용됐어요. 같은 내용으로 다시 마치면 이미 만든 Discord 채널을 이어서 써요.",
                "Setup was partially applied. Retrying with the same payload will reuse the existing Discord channels.",
              )
            : "";
        setError([data.error || tr("설정을 저장하지 못했어요.", "Failed to save"), retryHint].filter(Boolean).join(" "));
      }
    } catch {
      setError(tr("설정을 마치지 못했어요. 잠시 뒤 다시 시도해 주세요.", "Failed to complete"));
    }
    setCompleting(false);
  }, [
    agents,
    commandToken,
    channelAssignments,
    providerBots,
    completionReady,
    confirmRerunOverwrite,
    hasExistingSetup,
    notifyToken,
    onComplete,
    ownerId,
    primaryProvider,
    selectedGuild,
    selectedTemplate,
    setCompleting,
    setCompletionChecklist,
    setDraftNoticeVisible,
    setError,
    setResumeState,
    tr,
  ]);

  return {
    addCustomAgent,
    checkProviders,
    chooseAgentKind,
    fetchChannels,
    generateAiPrompt,
    handleComplete,
    invitePermissions: ONBOARDING_INVITE_PERMISSIONS,
    makeInviteUrl: makeOnboardingInviteUrl,
    removeAgent,
    selectTemplate,
    validateStep1,
  };
}
