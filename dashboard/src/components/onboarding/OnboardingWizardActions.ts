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
import questions from "./secretaryAnswers.json";
import { TEMPLATES } from "./templates";
import type { CompletionChecklistItem } from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;
type Setter<T> = Dispatch<SetStateAction<T>>;

const ONBOARDING_ACTION_TIMEOUT_MS = 5 * 60_000;

export function postOptions(body: unknown) {
  return {
    method: "POST",
    body: JSON.stringify(body),
    timeoutMs: ONBOARDING_ACTION_TIMEOUT_MS,
    suppressErrorToast: true,
  };
}

async function validateBotToken(token: string): Promise<BotInfo> {
  return request("/api/onboarding/validate-token", postOptions({ token }), "OnboardingValidateTokenResponse");
}

export const ONBOARDING_INVITE_PERMISSIONS = {
  provider: (2048 + 65536 + 8192 + 17179869184 + 34359738368 + 274877906944).toString(),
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
  engine: string | null;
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
  engine,
  hasExistingSetup,
  notifyToken,
  onComplete,
  ownerId,
  primaryProvider,
  selectedGuild,
  selectedTemplate,
  setAgents,
  setCommandBotInfo,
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
  async function validateStep1() {
    setValidating(true);
    setError("");
    try {
      if (new Set(providerBots.map((bot) => bot.provider)).size !== providerBots.length) {
        setError(tr("봇마다 다른 AI 서비스를 골라 주세요.", "Choose a different AI service for each bot."));
        return;
      }
      const tokens = [...providerBots.map((bot) => bot.token), commandToken, notifyToken]
        .map((token) => token.trim()).filter(Boolean);
      if (new Set(tokens).size !== tokens.length) {
        setError(tr("봇마다 다른 토큰을 사용해 주세요.", "Use a different token for each bot."));
        return;
      }
      for (let i = 0; i < providerBots.length; i += 1) {
        const trimmedToken = providerBots[i].token?.trim() || "";
        if (!trimmedToken) {
          setError(
            tr(
              `AI 서비스 봇 ${i + 1}의 토큰을 넣어 주세요.`,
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
              `AI 서비스 봇 ${i + 1}의 토큰이 맞지 않아요.`,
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
  }

  const providerCheck = useRef(0);
  const checkProviders = useCallback(async () => {
    const current = ++providerCheck.current;
    setCheckingProviders(true);
    const providers = [...new Set(providerBots.map((bot) => bot.provider))];
    const statuses: Record<string, ProviderStatus> = {};
    for (const provider of providers) {
      try {
        const result = await request("/api/onboarding/check-provider", postOptions({ provider }), "OnboardingProviderCheckResponse");
        if (!("installed" in result) || (result.failure_kind && result.failure_kind !== "not_found")) {
          statuses[provider] = {
            installed: "installed" in result && result.installed,
            logged_in: false,
            failure_kind: "unavailable",
            ...("login" in result ? { login: result.login } : {}),
          };
        } else {
          statuses[provider] = result;
        }
      } catch {
        statuses[provider] = { installed: false, logged_in: false, failure_kind: "unavailable" };
      }
    }
    if (current !== providerCheck.current) return;
    setProviderStatuses(statuses);
    setCheckingProviders(false);
  }, [providerBots, setCheckingProviders, setProviderStatuses]);

  const channelCheck = useRef(0);
  const fetchChannels = useCallback(async () => {
    const current = ++channelCheck.current;
    const token = commandToken.trim() || providerBots[0]?.token.trim();
    setGuilds([]);
    if (!token) return;
    try {
      const data = await request("/api/onboarding/channels", postOptions({ token }), "OnboardingChannelsResponse");
      if (current !== channelCheck.current) return;
      if (data.error || !data.guilds?.length) throw new Error();
      const guilds = data.guilds.filter((guild) => guild.id && guild.name).map((guild) => ({
        ...guild,
        channels: guild.channels.filter((channel): channel is SelectableOnboardingGuild["channels"][number] =>
          Boolean(channel.id && channel.name)),
      }));
      if (!guilds.length) throw new Error();
      if (commandToken.trim()) setError("");
      setGuilds(guilds);
      if (guilds.length === 1) setSelectedGuild((prev) => prev || guilds[0].id);
    } catch {
      if (current === channelCheck.current && commandToken.trim()) setError(tr("채널 목록을 확인하지 못했어요. 봇의 서버 참여와 권한을 확인한 뒤 다시 불러오세요.", "Could not verify channels. Check bot membership and permissions, then reload."));
    }
  }, [commandToken, providerBots, setError, setGuilds, setSelectedGuild, tr]);

  function selectTemplate(key: string, id: string) {
    const agent = TEMPLATES.find((item) => item.key === key)?.agents.find((role) => role.id === id);
    if (!agent) return;
    setSelectedTemplate(key);
    setAgents([{ ...agent, custom: false }]);
    setExpandedAgent(null);
  }

  function addCustomAgent() {
    const name = customName.trim();
    if (!name) return;
    const desc = customDesc.trim();
    const nameEn = customNameEn.trim() || name;
    const descEn = customDescEn.trim() || desc || nameEn;
    const slug = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
    const id = slug || "agent-1";
    const prompt = `당신은 ${name}입니다. ${
      desc || `${name}의 역할을 수행합니다`
    }.\n\n## 소통 원칙\n- 한국어로 소통합니다\n- 간결하고 명확하게 답변합니다\n- 필요시 확인 질문을 합니다`;
    setSelectedTemplate("solo");
    setAgents([
      { id, name, nameEn, description: desc, descriptionEn: descEn, prompt, custom: true },
    ]);
    setExpandedAgent(id);
    setCustomName("");
    setCustomDesc("");
    setCustomNameEn("");
    setCustomDescEn("");
  }

  function removeAgent(id: string) {
    setAgents((prev) => prev.filter((agent) => agent.id !== id));
  }

  async function chooseAgentKind(agentId: string, kind: AgentKind | undefined) {
    const change = (next: (agent: AgentDef) => Partial<AgentDef>) =>
      setAgents((prev) => prev.map((item) => (item.id === agentId ? { ...item, ...next(item) } : item)));
    change(() => ({ kind, secretaryAnswers: null }));
    if (kind !== "secretary") return;
    const saved = await request(`/api/agents/${encodeURIComponent(agentId)}`, { suppressErrorToast: true }, "AgentResponse").then(
      ({ agent }) => agent.secretary_answers,
      (error) => (error instanceof ApiRequestError && error.status === 404 ? questions.map(() => null) : null),
    );
    change((agent) => (agent.kind === kind ? { secretaryAnswers: agent.secretaryAnswers ?? saved } : {}));
  }

  async function generateAiPrompt(agentId: string) {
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
          prev.map((item) => (item.id === agentId ? { ...item, prompt: data.prompt ?? item.prompt } : item)),
        );
      }
    } catch {
      setError(tr("초안을 만들지 못했어요. 다시 시도하거나 프롬프트를 직접 적어 주세요.", "Could not generate a draft. Try again or enter the prompt yourself."));
    }
    setGeneratingPrompt(false);
  }

  const applying = useRef(false);
  async function handleComplete() {
    if (applying.current) return;
    if (!completionReady) {
      setError(
        tr(
          "‘확인할 것’에 남은 항목을 먼저 끝내 주세요.",
          "Resolve the failed checklist items before completing setup.",
        ),
      );
      return;
    }

    applying.current = true;
    setCompleting(true);
    setCompletionChecklist(null);
    setError("");
    try {
      const data = await requestOnboardingCompleteWithErrorBody(postOptions({
        token: providerBots[0]?.token.trim() || "",
        command_token: commandToken.trim() || null,
        notify_token: notifyToken.trim() || null,
        provider_token_2: providerBots[1]?.token.trim() || null,
        provider_provider_2: providerBots[1]?.provider ?? null,
        provider_token_3: providerBots[2]?.token.trim() || null,
        provider_provider_3: providerBots[2]?.provider ?? null,
        guild_id: selectedGuild,
        owner_id: ownerId || null,
        provider: primaryProvider,
        engine,
        template: selectedTemplate || null,
        rerun_policy: hasExistingSetup && confirmRerunOverwrite ? "replace_existing" : "reuse_existing",
        channels: channelAssignments.map((assignment) => {
          const agent = agents.find((item) => item.id === assignment.agentId);
          return {
            channel_id: assignment.channelId,
            channel_name: assignment.channelName,
            role_id: assignment.agentId,
            description: agent?.description || null,
            system_prompt: agent?.prompt || null,
            kind: agent?.kind,
            secretary_answers: agent?.secretaryAnswers,
          };
        }),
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
        const progress = data.completion_state;
        let retryHint = "";
        if (data.partial_apply || progress?.partial_apply) {
          retryHint = progress?.stage === "channels_resolved" && !progress.channels.some((c) => c.created)
            ? tr(
                "채널 목록을 다시 확인하세요. 새 채널이 없으면 다시 시도하거나 다른 채널을 선택할 수 있어요.",
                "Refresh the channel list. If the new channel is absent, retry or choose another channel.",
              )
            : tr(
                "일부만 적용됐어요. 같은 내용으로 다시 마치면 이미 만든 Discord 채널을 이어서 써요.",
                "Setup was partially applied. Retry with the same choices to reuse the Discord channel.",
              );
        }
        setError([data.error || tr("설정을 저장하지 못했어요.", "Failed to save"), retryHint].filter(Boolean).join(" "));
      }
    } catch {
      setError(tr("설정을 마쳤는지 확인하지 못했어요. Discord에 새 채널이 생겼는지 본 뒤 다시 시도해 주세요.", "Could not confirm that setup finished. Check Discord for new channels, then try again."));
    } finally {
      applying.current = false;
      setCompleting(false);
    }
  }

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
