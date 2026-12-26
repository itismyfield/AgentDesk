import type { SelectableOnboardingGuild as Guild } from "./onboardingDraft";
import { useState, useEffect, useCallback, useRef } from "react";
import {
  readOnboardingDraft,
  type AgentDef,
  type BotInfo,
  type ChannelAssignment,
  type ProviderBotEntry,
  type OnboardingDraft,
  type OnboardingResumeState,
  type ProviderStatus,
} from "./onboardingDraft";
import { providerSuffix } from "./onboarding/providerConfig";
import type { CompletionChecklistItem } from "./onboarding/OnboardingWizardSections";
import { useEngineSetup } from "./onboarding/EngineSetup";
import { useOnboardingWizardActions } from "./onboarding/OnboardingWizardActions";
import { buildOnboardingWizardDerived } from "./onboarding/OnboardingWizardDerived";
import { useOnboardingDraftLifecycle } from "./onboarding/useOnboardingDraftLifecycle";
import {
  ONBOARDING_WIZARD_STYLES,
  OnboardingWizardLayout,
} from "./onboarding/OnboardingWizardLayout";

// ── Types ─────────────────────────────────────────────


interface Props {
  isKo: boolean;
  onComplete: () => void;
}

// ── Main Component ────────────────────────────────────

export default function OnboardingWizard({ isKo, onComplete }: Props) {
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  const initialDraftRef = useRef<OnboardingDraft | null>(null);
  if (initialDraftRef.current === null) {
    initialDraftRef.current = readOnboardingDraft();
  }
  const suppressNextServerDraftSyncRef = useRef(false);
  const initialDraft = initialDraftRef.current;
  const railItemRefs = useRef<Record<number, HTMLDivElement | null>>({});
  const stepHeadingRef = useRef<HTMLHeadingElement | null>(null);

  // Step control
  const [engine, setEngine] = useState(initialDraft?.engine ?? null);
  const [step, setStep] = useState(initialDraft?.step ?? 1);
  const TOTAL_STEPS = 5;

  // Step 1: Bot tokens
  const [providerBots, setProviderBots] = useState<ProviderBotEntry[]>(
    initialDraft?.providerBots.length
      ? initialDraft.providerBots
      : [{ provider: "claude", token: "", botInfo: null }],
  );
  const [commandToken, setCommandToken] = useState(initialDraft?.commandToken ?? "");
  const [notifyToken, setNotifyToken] = useState(initialDraft?.notifyToken ?? "");
  const [commandBotInfo, setCommandBotInfo] = useState<BotInfo | null>(initialDraft?.commandBotInfo ?? null);
  const [notifyBotInfo, setNotifyBotInfo] = useState<BotInfo | null>(initialDraft?.notifyBotInfo ?? null);
  const [validating, setValidating] = useState(false);

  // Step 2: Provider verification
  const [providerStatuses, setProviderStatuses] = useState<Record<string, ProviderStatus>>(initialDraft?.providerStatuses ?? {});
  const [checkingProviders, setCheckingProviders] = useState(false);

  // Step 3: Agent selection
  const [selectedTemplate, setSelectedTemplate] = useState<string | null>(initialDraft?.selectedTemplate ?? null);
  const [agents, setAgents] = useState<AgentDef[]>(initialDraft?.agents ?? []);
  const [customName, setCustomName] = useState(initialDraft?.customName ?? "");
  const [customDesc, setCustomDesc] = useState(initialDraft?.customDesc ?? "");
  const [customNameEn, setCustomNameEn] = useState(initialDraft?.customNameEn ?? "");
  const [customDescEn, setCustomDescEn] = useState(initialDraft?.customDescEn ?? "");
  const [generatingPrompt, setGeneratingPrompt] = useState(false);
  const [expandedAgent, setExpandedAgent] = useState<string | null>(initialDraft?.expandedAgent ?? null);

  // Step 4: Channel setup
  const [guilds, setGuilds] = useState<Guild[]>([]);
  const [selectedGuild, setSelectedGuild] = useState(initialDraft?.selectedGuild ?? "");
  const [channelAssignments, setChannelAssignments] = useState<ChannelAssignment[]>(initialDraft?.channelAssignments ?? []);

  // Step 5: Owner
  const [ownerId, setOwnerId] = useState(initialDraft?.ownerId ?? "");
  const [hasExistingSetup, setHasExistingSetup] = useState(initialDraft?.hasExistingSetup ?? false);
  const [confirmRerunOverwrite, setConfirmRerunOverwrite] = useState(initialDraft?.confirmRerunOverwrite ?? false);
  const [draftNoticeVisible, setDraftNoticeVisible] = useState(Boolean(initialDraft));
  const [completing, setCompleting] = useState(false);
  const [completionChecklist, setCompletionChecklist] = useState<CompletionChecklistItem[] | null>(null);
  const [error, setError] = useState("");
  const [draftSyncReady, setDraftSyncReady] = useState(false);
  const [resumeState, setResumeState] = useState<OnboardingResumeState>("none");

  const primaryProvider = providerBots[0]?.provider ?? "claude";
  const uniqueProviders = [...new Set(providerBots.map((bot) => bot.provider))];
  const dependenciesEnabled = draftSyncReady && step >= 2;
  const engineSetup = useEngineSetup(dependenciesEnabled, engine, setEngine);
  const validatedProviderCount = providerBots.filter((bot) => bot.botInfo?.valid).length;
  const providerBotsReady =
    providerBots.length > 0 &&
    providerBots.every((bot) => Boolean(bot.token.trim()) && Boolean(bot.botInfo?.valid));
  const commandReady = Boolean(commandToken.trim()) && Boolean(commandBotInfo?.valid);
  const notifyReady = !notifyToken.trim() || Boolean(notifyBotInfo?.valid);
  const providersReady =
    uniqueProviders.length > 0 &&
    uniqueProviders.every(
      (provider) => providerStatuses[provider]?.installed && providerStatuses[provider]?.logged_in && providerStatuses[provider]?.install && providerStatuses[provider]?.login,
    );
  const agentsReady =
    agents.length > 0 &&
    agents.every((agent) => Boolean(agent.prompt.trim()));
  const customAgents = agents.filter((agent) => agent.custom);
  const customAgentsReady = customAgents.every((agent) => Boolean(agent.description.trim()));
  const hasSelectedGuild = Boolean(selectedGuild.trim());
  const channelAssignmentsReady =
    agents.length > 0 &&
    channelAssignments.length === agents.length &&
    channelAssignments.every(
      (assignment) =>
        Boolean((assignment.channelId || assignment.channelName).trim()) &&
        Boolean((assignment.channelName || assignment.recommendedName).trim()),
    );
  const newChannelCount = channelAssignments.filter((assignment) => !assignment.channelId).length;
  const ownerIdValid = !ownerId.trim() || /^\d{17,20}$/.test(ownerId.trim());
  const overwriteAcknowledged = !hasExistingSetup || confirmRerunOverwrite;
  const completionReady =
    draftSyncReady && Boolean(engineSetup?.ready) && !checkingProviders &&
    providerBotsReady &&
    commandReady &&
    providersReady &&
    agentsReady &&
    hasSelectedGuild &&
    channelAssignmentsReady &&
    ownerIdValid &&
    notifyReady &&
    overwriteAcknowledged;

  const setRailItemRef = useCallback((stepNumber: number, node: HTMLDivElement | null) => {
    railItemRefs.current[stepNumber] = node;
  }, []);

  const goToStep = useCallback((nextStep: number) => {
    setStep(nextStep);
    setError("");
  }, []);

  const {
    addCustomAgent,
    checkProviders,
    chooseAgentKind,
    fetchChannels,
    generateAiPrompt,
    handleComplete,
    invitePermissions,
    makeInviteUrl,
    removeAgent,
    selectTemplate,
    validateStep1,
  } = useOnboardingWizardActions({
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
    engine: engineSetup?.engine ?? null,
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
  });

  const { resetDraft } = useOnboardingDraftLifecycle({
    engine,
    setEngine,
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
    providerStatuses,
    selectedGuild,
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
    setSelectedTemplate,
    setStep,
    step,
    suppressNextServerDraftSyncRef,
  });

  useEffect(() => {
    railItemRefs.current[step]?.scrollIntoView({
      behavior: "smooth",
      block: "nearest",
      inline: "center",
    });

    window.requestAnimationFrame(() => {
      stepHeadingRef.current?.focus();
    });
  }, [step]);

  useEffect(() => {
    if (dependenciesEnabled) void checkProviders();
  }, [dependenciesEnabled, checkProviders]);

  useEffect(() => {
    if (step === 4 && guilds.length === 0) void fetchChannels();
  }, [step, guilds.length, fetchChannels]);

  useEffect(() => {
    if (agents.length > 0) {
      const suffix = providerSuffix(primaryProvider);
      setChannelAssignments((prev) => {
        const previousByAgent = new Map(
          prev.map((assignment) => [assignment.agentId, assignment]),
        );
        return agents.map((agent) => {
          const existing = previousByAgent.get(agent.id);
          const recommendedName = `${agent.id}-${suffix}`;
          return {
            agentId: agent.id,
            agentName: agent.name,
            recommendedName,
            channelId: existing?.channelId ?? "",
            channelName:
              existing?.channelName || existing?.recommendedName || recommendedName,
          };
        });
      });
    } else {
      setChannelAssignments([]);
    }
  }, [agents, primaryProvider]);

  const guild = guilds.find((g) => g.id === selectedGuild);
  const {
    applySummary,
    draftNoticeDetail,
    draftNoticeTitle,
    step1Checklist,
    step3Checklist,
    step4Checklist,
    step5Checklist,
    stepStatusItems,
  } = buildOnboardingWizardDerived({
    agents,
    agentsReady,
    commandReady,
    channelAssignments,
    channelAssignmentsReady,
    providerBots,
    providerBotsReady,
    completionChecklist,
    completionReady,
    customAgentsReady,
    requiredProgramsReady: Boolean(engineSetup?.ready),
    hasExistingSetup,
    hasSelectedGuild,
    isKo,
    newChannelCount,
    notifyReady,
    notifyToken,
    ownerId,
    ownerIdValid,
    overwriteAcknowledged,
    providerStatuses,
    resumeState,
    selectedTemplate,
    step,
    tr,
    uniqueProviders,
    validatedProviderCount,
  });

  // ── Render ──────────────────────────────────────────

  return (
    <OnboardingWizardLayout
      addCustomAgent={addCustomAgent}
      agents={agents}
      commandBotInfo={commandBotInfo}
      commandReady={commandReady}
      commandToken={commandToken}
      applySummary={applySummary}
      channelAssignments={channelAssignments}
      channelAssignmentsReady={channelAssignmentsReady}
      checkProviders={checkProviders}
      checkingProviders={checkingProviders}
      providerBots={providerBots}
      providerBotsReady={providerBotsReady}
      completing={completing}
      completionChecklist={completionChecklist}
      completionReady={completionReady}
      confirmRerunOverwrite={confirmRerunOverwrite}
      customDesc={customDesc}
      customDescEn={customDescEn}
      customName={customName}
      customNameEn={customNameEn}
      draftNoticeDetail={draftNoticeDetail}
      draftNoticeTitle={draftNoticeTitle}
      draftNoticeVisible={draftNoticeVisible}
      engineSetup={engineSetup}
      error={error}
      expandedAgent={expandedAgent}
      chooseAgentKind={chooseAgentKind}
      generateAiPrompt={generateAiPrompt}
      generatingPrompt={generatingPrompt}
      goToStep={goToStep}
      guild={guild}
      guilds={guilds}
      handleComplete={handleComplete}
      hasExistingSetup={hasExistingSetup}
      hasSelectedGuild={hasSelectedGuild}
      invitePermissions={invitePermissions}
      isKo={isKo}
      makeInviteUrl={makeInviteUrl}
      notifyBotInfo={notifyBotInfo}
      notifyToken={notifyToken}
      onComplete={onComplete}
      ownerId={ownerId}
      providerStatuses={providerStatuses}
      providersReady={providersReady}
      resetDraft={resetDraft}
      removeAgent={removeAgent}
      selectTemplate={selectTemplate}
      selectedGuild={selectedGuild}
      selectedTemplate={selectedTemplate}
      setAgents={setAgents}
      setCommandToken={setCommandToken}
      setChannelAssignments={setChannelAssignments}
      setProviderBots={setProviderBots}
      setConfirmRerunOverwrite={setConfirmRerunOverwrite}
      setCustomDesc={setCustomDesc}
      setCustomDescEn={setCustomDescEn}
      setCustomName={setCustomName}
      setCustomNameEn={setCustomNameEn}
      setDraftNoticeVisible={setDraftNoticeVisible}
      setExpandedAgent={setExpandedAgent}
      setItemRef={setRailItemRef}
      setNotifyToken={setNotifyToken}
      setOwnerId={setOwnerId}
      setSelectedGuild={setSelectedGuild}
      step={step}
      step1Checklist={step1Checklist}
      step3Checklist={step3Checklist}
      step4Checklist={step4Checklist}
      step5Checklist={step5Checklist}
      stepHeadingRef={stepHeadingRef}
      stepStatusItems={stepStatusItems}
      styles={ONBOARDING_WIZARD_STYLES}
      totalSteps={TOTAL_STEPS}
      tr={tr}
      validating={validating}
      validateStep1={validateStep1}
    />
  );

}
