import {
  useCallback,
  useEffect,
  type Dispatch,
  type MutableRefObject,
  type SetStateAction,
} from "react";
import {
  agentToServerDraft,
  clearOnboardingDraft,
  isMeaningfulOnboardingDraft,
  pickPreferredOnboardingDraft,
  restoreServerDraftLocation,
  serverDraftToLocalDraft,
  writeOnboardingDraft,
  type AgentDef,
  type BotInfo,
  type ChannelAssignment,
  type ProviderBotEntry,
  type OnboardingDraft,
  type OnboardingResumeState,
  type SelectableOnboardingGuild,
  type ProviderStatus,
} from "../onboardingDraft";
import { request } from "../../api/httpClient";
import type { CompletionChecklistItem } from "./OnboardingWizardSections";

type Setter<T> = Dispatch<SetStateAction<T>>;

interface UseOnboardingDraftLifecycleArgs extends Omit<OnboardingDraft, "version" | "updatedAtMs"> {
  completionChecklist: CompletionChecklistItem[] | null;
  draftSyncReady: boolean;
  initialDraftRef: MutableRefObject<OnboardingDraft | null>;
  isKo: boolean;
  setEngine: Setter<string | null>;
  setAgents: Setter<AgentDef[]>;
  setCommandBotInfo: Setter<BotInfo | null>;
  setCommandToken: Setter<string>;
  setChannelAssignments: Setter<ChannelAssignment[]>;
  setProviderBots: Setter<ProviderBotEntry[]>;
  setCompletionChecklist: Setter<CompletionChecklistItem[] | null>;
  setConfirmRerunOverwrite: Setter<boolean>;
  setCustomDesc: Setter<string>;
  setCustomDescEn: Setter<string>;
  setCustomName: Setter<string>;
  setCustomNameEn: Setter<string>;
  setDraftNoticeVisible: Setter<boolean>;
  setDraftSyncReady: Setter<boolean>;
  setError: Setter<string>;
  setExpandedAgent: Setter<string | null>;
  setGuilds: Setter<SelectableOnboardingGuild[]>;
  setHasExistingSetup: Setter<boolean>;
  setNotifyBotInfo: Setter<BotInfo | null>;
  setNotifyToken: Setter<string>;
  setOwnerId: Setter<string>;
  setProviderStatuses: Setter<Record<string, ProviderStatus>>;
  setResumeState: Setter<OnboardingResumeState>;
  setSelectedGuild: Setter<string>;
  setSelectedTemplate: Setter<string | null>;
  setStep: Setter<number>;
  setRequired: Setter<string[] | null>;
  suppressNextServerDraftSyncRef: MutableRefObject<boolean>;
}

export function useOnboardingDraftLifecycle({
  agents,
  commandBotInfo,
  commandToken,
  channelAssignments,
  providerBots,
  completionChecklist,
  confirmRerunOverwrite,
  customDesc,
  customDescEn,
  customName,
  customNameEn,
  draftSyncReady,
  expandedAgent,
  hasExistingSetup,
  initialDraftRef,
  isKo,
  notifyBotInfo,
  notifyToken,
  ownerId,
  selectedGuild,
  engine,
  selectedTemplate,
  setAgents,
  setCommandBotInfo,
  setCommandToken,
  setChannelAssignments,
  setProviderBots,
  setCompletionChecklist,
  setConfirmRerunOverwrite,
  setCustomDesc,
  setCustomDescEn,
  setCustomName,
  setCustomNameEn,
  setDraftNoticeVisible,
  setDraftSyncReady,
  setError,
  setExpandedAgent,
  setGuilds,
  setHasExistingSetup,
  setNotifyBotInfo,
  setNotifyToken,
  setOwnerId,
  setProviderStatuses,
  setResumeState,
  setSelectedGuild,
  setEngine,
  setSelectedTemplate,
  setStep,
  step,
  suppressNextServerDraftSyncRef,
  setRequired,
}: UseOnboardingDraftLifecycleArgs) {
  const applyDraft = useCallback(
    (draft: OnboardingDraft | null) => {
      initialDraftRef.current = draft;
      setStep(1);
      setProviderBots(
        draft?.providerBots.length
          ? draft.providerBots
          : [{ provider: "claude", token: "", botInfo: null }],
      );
      setCommandToken(draft?.commandToken ?? "");
      setNotifyToken(draft?.notifyToken ?? "");
      setCommandBotInfo(draft?.commandBotInfo ?? null);
      setNotifyBotInfo(draft?.notifyBotInfo ?? null);
      setProviderStatuses({});
      setEngine(draft?.engine ?? null);
      setSelectedTemplate(draft?.selectedTemplate ?? null);
      setAgents(draft?.agents ?? []);
      setCustomName(draft?.customName ?? "");
      setCustomDesc(draft?.customDesc ?? "");
      setCustomNameEn(draft?.customNameEn ?? "");
      setCustomDescEn(draft?.customDescEn ?? "");
      setExpandedAgent(draft?.expandedAgent ?? null);
      setSelectedGuild(draft?.selectedGuild ?? "");
      setChannelAssignments(draft?.channelAssignments ?? []);
      setOwnerId(draft?.ownerId ?? "");
      if (draft) setHasExistingSetup(draft.hasExistingSetup);
      setConfirmRerunOverwrite(false);
      setCompletionChecklist(null);
      setError("");
      setDraftNoticeVisible(Boolean(draft));
    },
    [
      initialDraftRef,
      setAgents,
      setCommandBotInfo,
      setCommandToken,
      setChannelAssignments,
      setProviderBots,
      setCompletionChecklist,
      setConfirmRerunOverwrite,
      setCustomDesc,
      setCustomDescEn,
      setCustomName,
      setCustomNameEn,
      setDraftNoticeVisible,
      setError,
      setExpandedAgent,
      setHasExistingSetup,
      setNotifyBotInfo,
      setNotifyToken,
      setOwnerId,
      setProviderStatuses,
      setSelectedGuild,
      setEngine,
      setSelectedTemplate,
      setStep,
    ],
  );

  function resetDraft() {
    clearOnboardingDraft();
    applyDraft(null);
    setGuilds([]);
    setResumeState("none");
    void request("/api/onboarding/draft", {
      method: "DELETE",
      suppressErrorToast: true,
    }, "OnboardingDraftDeletedResponse").catch(() => {});
  }

  useEffect(() => {
    let cancelled = false;
    let retry: ReturnType<typeof setTimeout>;
    let delay = 1000;
    let controller: AbortController;
    const partialApplyMessage = isKo
      ? "설정이 중단됐어요. 토큰을 다시 확인하고 채널 목록에서 지난번 채널을 확인해 주세요."
      : "Setup was interrupted. Verify tokens again and check the previous channels in the list.";

    async function loadInitialState() {
      controller = new AbortController();
      const options = { signal: controller.signal, maxRetries: 0, suppressErrorToast: true };
      try {
        const [statusData, draftData] = await Promise.all([
          request("/api/onboarding/status", options, "OnboardingConnectionStatus"),
          request("/api/onboarding/draft", options, "OnboardingDraftResponse"),
        ]);
        if (cancelled) return;

        const serverDraft = serverDraftToLocalDraft(draftData?.draft);
        const serverHasExistingSetup = statusData.setup_mode === "rerun";
        const preferredDraft = pickPreferredOnboardingDraft(
          initialDraftRef.current,
          serverDraft,
        );
        const nextResumeState =
          draftData?.resume_state ?? statusData.resume_state ?? "none";

        setResumeState(nextResumeState);

        if (preferredDraft) {
          suppressNextServerDraftSyncRef.current = preferredDraft === serverDraft;
          const draftToApply = restoreServerDraftLocation(preferredDraft, statusData, draftData?.completion_state);
          applyDraft({
            ...draftToApply,
            hasExistingSetup: serverHasExistingSetup || draftToApply.hasExistingSetup,
          });
        } else {
          suppressNextServerDraftSyncRef.current = true;
          setHasExistingSetup(serverHasExistingSetup);
          if (statusData.owner_id) setOwnerId(statusData.owner_id);
          if (statusData.guild_id) setSelectedGuild(statusData.guild_id);
        }
        setError(nextResumeState === "partial_apply" ? partialApplyMessage : "");
        setDraftSyncReady(true);
      } catch {
        if (cancelled) return;
        controller.abort();
        setError(isKo ? "서버 연결을 확인해 주세요. 저장된 설정을 다시 불러올게요." : "Check the server connection. Retrying saved setup.");
        retry = setTimeout(loadInitialState, delay);
        delay = Math.min(10_000, delay * 2);
      }
    }

    void loadInitialState();
    return () => {
      cancelled = true;
      clearTimeout(retry);
      controller.abort();
    };
  }, [
    applyDraft,
    initialDraftRef,
    isKo,
    setDraftSyncReady,
    setError,
    setHasExistingSetup,
    setOwnerId,
    setResumeState,
    setSelectedGuild,
    suppressNextServerDraftSyncRef,
  ]);

  useEffect(() => {
    if (!draftSyncReady || completionChecklist) return;
    setRequired(null);
    const nextDraft: OnboardingDraft = {
      version: 1,
      updatedAtMs: Date.now(),
      step,
      providerBots,
      commandToken,
      notifyToken,
      commandBotInfo,
      notifyBotInfo,
      providerStatuses: {},
      engine,
      selectedTemplate,
      agents,
      customName,
      customDesc,
      customNameEn,
      customDescEn,
      expandedAgent,
      selectedGuild,
      channelAssignments,
      ownerId,
      hasExistingSetup,
      confirmRerunOverwrite,
    };
    const skipServerSync = suppressNextServerDraftSyncRef.current;
    suppressNextServerDraftSyncRef.current = false;
    const meaningful = isMeaningfulOnboardingDraft(nextDraft);
    initialDraftRef.current = meaningful ? nextDraft : null;
    if (meaningful) writeOnboardingDraft(nextDraft);
    else clearOnboardingDraft();

    if (skipServerSync) return;

    const controller = new AbortController();
    if (!meaningful) {
      void request("/api/onboarding/draft", {
        method: "DELETE",
        signal: controller.signal,
        suppressErrorToast: true,
      }, "OnboardingDraftDeletedResponse").catch(() => {});
      return () => controller.abort();
    }

    const timer = window.setTimeout(() => {
      void request("/api/onboarding/draft", {
        method: "PUT",
        suppressErrorToast: true,
        body: JSON.stringify({
          version: nextDraft.version,
          updated_at_ms: nextDraft.updatedAtMs,
          step: nextDraft.step,
          provider_bots: nextDraft.providerBots.map((bot) => ({
            provider: bot.provider,
            token: bot.token,
            bot_info: bot.botInfo,
          })),
          command_token: nextDraft.commandToken,
          notify_token: nextDraft.notifyToken,
          command_bot_info: nextDraft.commandBotInfo,
          notify_bot_info: nextDraft.notifyBotInfo,
          provider_statuses: nextDraft.providerStatuses,
          engine: nextDraft.engine,
          selected_template: nextDraft.selectedTemplate,
          agents: nextDraft.agents.map(agentToServerDraft),
          custom_name: nextDraft.customName,
          custom_desc: nextDraft.customDesc,
          custom_name_en: nextDraft.customNameEn,
          custom_desc_en: nextDraft.customDescEn,
          expanded_agent: nextDraft.expandedAgent,
          selected_guild: nextDraft.selectedGuild,
          channel_assignments: nextDraft.channelAssignments.map((assignment) => ({
            agent_id: assignment.agentId,
            agent_name: assignment.agentName,
            recommended_name: assignment.recommendedName,
            channel_id: assignment.channelId,
            channel_name: assignment.channelName,
          })),
          owner_id: nextDraft.ownerId,
          has_existing_setup: nextDraft.hasExistingSetup,
          confirm_rerun_overwrite: nextDraft.confirmRerunOverwrite,
        }),
        signal: controller.signal,
      }, "OnboardingDraftSavedResponse").then(({ required }) => {
        if (!controller.signal.aborted) setRequired(required);
      }).catch(() => {
        if (!controller.signal.aborted) setError(isKo ? "입력을 확인하고 다시 시도하세요." : "Check the inputs and try again.");
      });
    }, 300);

    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [
    agents,
    commandBotInfo,
    commandToken,
    channelAssignments,
    providerBots,
    completionChecklist,
    confirmRerunOverwrite,
    customDesc,
    customDescEn,
    customName,
    customNameEn,
    draftSyncReady,
    expandedAgent,
    hasExistingSetup,
    initialDraftRef,
    notifyBotInfo,
    notifyToken,
    ownerId,
    selectedGuild,
    engine,
    selectedTemplate,
    step,
    isKo,
    setError,
    setRequired,
    suppressNextServerDraftSyncRef,
  ]);

  return { resetDraft };
}
