import type { SelectableOnboardingGuild as Guild } from "./onboardingDraft";
import { useState, useEffect, useCallback, useRef, useImperativeHandle, type Ref } from "react";
import {
  discordChannelName,
  readOnboardingDraft,
  type AgentDef,
  type BotInfo,
  type ChannelAssignment,
  type ProviderBotEntry,
  type OnboardingDraft,
  type OnboardingResumeState,
  type ProviderStatus,
} from "./onboardingDraft";
import { providerLabel, providerSuffix } from "./onboarding/providerConfig";
import type { CompletionChecklistItem } from "./onboarding/OnboardingWizardSections";
import { useEngineSetup } from "./onboarding/EngineSetup";
import { useOnboardingWizardActions } from "./onboarding/OnboardingWizardActions";
import { buildOnboardingWizardDerived } from "./onboarding/OnboardingWizardDerived";
import { useOnboardingDraftLifecycle } from "./onboarding/useOnboardingDraftLifecycle";
import { OnboardingWizardLayout } from "./onboarding/OnboardingWizardLayout";
import { Step1BotConnection } from "./onboarding/Step1BotConnection";
import { Step2ProviderVerification } from "./onboarding/Step2ProviderVerification";
import { Step3AgentSelection } from "./onboarding/Step3AgentSelection";
import { Step4ChannelSetup } from "./onboarding/Step4ChannelSetup";
import { Step5OwnerConfirm } from "./onboarding/Step5OwnerConfirm";

export type OnboardingWizardHandle = { completed: boolean };

interface Props {
  ref?: Ref<OnboardingWizardHandle>;
  isKo: boolean;
  onComplete: () => void;
}

export default function OnboardingWizard({ isKo, onComplete, ref }: Props) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const initialDraftRef = useRef<OnboardingDraft | null>(null);
  if (initialDraftRef.current === null) {
    initialDraftRef.current = readOnboardingDraft();
  }
  const suppressNextServerDraftSyncRef = useRef(false);
  const initialDraft = initialDraftRef.current;
  const railItemRefs = useRef<Record<number, HTMLDivElement | null>>({});
  const stepHeadingRef = useRef<HTMLHeadingElement | null>(null);

  const [engine, setEngine] = useState(initialDraft?.engine ?? null);
  const [step, setStep] = useState(1);
  const [required, setRequired] = useState<string[] | null>(null);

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

  const [providerStatuses, setProviderStatuses] = useState<Record<string, ProviderStatus>>({});
  const [checkingProviders, setCheckingProviders] = useState(false);

  const [selectedTemplate, setSelectedTemplate] = useState<string | null>(initialDraft?.selectedTemplate ?? null);
  const [agents, setAgents] = useState<AgentDef[]>(initialDraft?.agents ?? []);
  const [customName, setCustomName] = useState(initialDraft?.customName ?? "");
  const [customDesc, setCustomDesc] = useState(initialDraft?.customDesc ?? "");
  const [customNameEn, setCustomNameEn] = useState(initialDraft?.customNameEn ?? "");
  const [customDescEn, setCustomDescEn] = useState(initialDraft?.customDescEn ?? "");
  const [generatingPrompt, setGeneratingPrompt] = useState(false);
  const [expandedAgent, setExpandedAgent] = useState<string | null>(initialDraft?.expandedAgent ?? null);

  const [guilds, setGuilds] = useState<Guild[]>([]);
  const [selectedGuild, setSelectedGuild] = useState(initialDraft?.selectedGuild ?? "");
  const [channelAssignments, setChannelAssignments] = useState<ChannelAssignment[]>(initialDraft?.channelAssignments ?? []);

  const [ownerId, setOwnerId] = useState(initialDraft?.ownerId ?? "");
  const [hasExistingSetup, setHasExistingSetup] = useState(initialDraft?.hasExistingSetup ?? false);
  const [confirmRerunOverwrite, setConfirmRerunOverwrite] = useState(initialDraft?.confirmRerunOverwrite ?? false);
  const [draftNoticeVisible, setDraftNoticeVisible] = useState(Boolean(initialDraft));
  const [completing, setCompleting] = useState(false);
  const [completionChecklist, setCompletionChecklist] = useState<CompletionChecklistItem[] | null>(null);
  useImperativeHandle(ref, () => ({ completed: completionChecklist !== null }), [completionChecklist]);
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
  const agentsReady = Boolean(required && !required.includes("agents"));
  const customAgentsReady = Boolean(required && !required.includes("description"));
  const guild = guilds.find((g) => g.id === selectedGuild);
  const hasSelectedGuild = Boolean(guild && required && !required.includes("selected_guild"));
  const unverified = channelAssignments.some((a) => a.channelId
    ? !guild?.channels.some((c) => c.id === a.channelId)
    : guild?.channels.some((c) => discordChannelName(c.name) === discordChannelName(a.channelName)));
  const channelAssignmentsReady = Boolean(!unverified && required && !required.includes("channel_assignments"));
  const newChannelCount = channelAssignments.filter((assignment) => !assignment.channelId).length;
  const ownerIdValid = !ownerId.trim() || /^\d{17,20}$/.test(ownerId.trim());
  const overwriteAcknowledged = Boolean(required && !required.includes("confirm_rerun_overwrite"));
  const completionReady = hasSelectedGuild && channelAssignmentsReady && ownerIdValid && required?.length === 0 && Boolean(engineSetup?.ready) && !checkingProviders &&
    providerBotsReady && commandReady && notifyReady && providersReady;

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
    setRequired,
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
    if (step === 4) void fetchChannels();
  }, [step, fetchChannels]);

  useEffect(() => {
    if (agents.length > 0) {
      const suffix = providerSuffix(primaryProvider);
      setChannelAssignments((prev) => {
        if (selectedTemplate === "solo" && agents.length === 1 && prev.length > 1 &&
          prev.every((entry) => entry.agentId === agents[0].id)) return prev;
        const previousByAgent = new Map(
          prev.map((assignment) => [assignment.agentId, assignment]),
        );
        return agents.map((agent) => {
          const existing = previousByAgent.get(agent.id);
          const recommendedName = discordChannelName(`${agent.id}-${suffix}`);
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
  }, [agents, primaryProvider, selectedTemplate]);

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

  if (!draftSyncReady) {
    return <div role="status">{error || tr("저장된 설정을 확인하고 있어요.", "Checking saved setup.")}</div>;
  }

  const stepProps = { goToStep, stepHeadingRef, tr };

  return (
    <OnboardingWizardLayout
      step={step}
      stepStatusItems={stepStatusItems}
      setItemRef={setRailItemRef}
      isKo={isKo}
      tr={tr}
      error={error}
      draft={draftNoticeVisible ? {
        title: draftNoticeTitle,
        detail: draftNoticeDetail,
        reset: resetDraft,
        dismiss: () => setDraftNoticeVisible(false),
      } : null}
      hasExistingSetup={hasExistingSetup}
      completion={completionChecklist ? {
        engineSetup,
        channel: channelAssignments[0]?.channelName,
        onComplete,
      } : null}
    >
      {step === 1 && (
        <Step1BotConnection
          {...stepProps}
          commandBotInfo={commandBotInfo}
          commandReady={commandReady}
          commandToken={commandToken}
          providerBots={providerBots}
          providerBotsReady={providerBotsReady}
          makeInviteUrl={makeInviteUrl}
          notifyBotInfo={notifyBotInfo}
          notifyToken={notifyToken}
          permissions={invitePermissions}
          setCommandToken={(token) => { setCommandBotInfo(null); setGuilds([]); setCommandToken(token); }}
          setProviderBots={setProviderBots}
          setNotifyToken={(token) => { setNotifyBotInfo(null); setNotifyToken(token); }}
          step1Checklist={step1Checklist}
          validating={validating}
          validateStep1={validateStep1}
        />
      )}

      {step > 2 && !completionChecklist && !checkingProviders && !providersReady && (
        <div role="status" className="text-sm text-[var(--warn-fg)]">
          {uniqueProviders.filter((provider) => !providerStatuses[provider]?.logged_in).map((provider) => {
            const status = providerStatuses[provider];
            return <div key={provider}>{providerLabel(provider)} · {status?.failure_kind === "unavailable" || !status
              ? status?.login || tr("CLI 상태를 확인하지 못했어요. 실행 경로와 권한을 확인한 뒤 다시 검사해 주세요.", "Cannot verify. Check CLI path and permissions, then re-check.")
              : status.installed ? status.login : tr("CLI를 설치하고 로그인해 주세요.", "Install the CLI and sign in.")}</div>;
          })}
          <button type="button" className="underline" onClick={() => goToStep(2)}>{tr("AI 서비스 확인으로 돌아가기", "Return to AI provider verification")}</button>
        </div>
      )}

      {step === 2 && (
        <Step2ProviderVerification
          {...stepProps}
          checkingProviders={checkingProviders}
          engineSetup={engineSetup}
          providerBots={providerBots}
          onCheckProviders={checkProviders}
          providerStatuses={providerStatuses}
          providersReady={providersReady}
        />
      )}

      {step === 3 && (
        <Step3AgentSelection
          {...stepProps}
          addCustomAgent={addCustomAgent}
          agents={agents}
          customDesc={customDesc}
          customDescEn={customDescEn}
          customName={customName}
          customNameEn={customNameEn}
          expandedAgent={expandedAgent}
          chooseAgentKind={chooseAgentKind}
          generateAiPrompt={generateAiPrompt}
          generatingPrompt={generatingPrompt}
          removeAgent={removeAgent}
          selectTemplate={selectTemplate}
          selectedTemplate={selectedTemplate}
          setAgents={setAgents}
          setCustomDesc={setCustomDesc}
          setCustomDescEn={setCustomDescEn}
          setCustomName={setCustomName}
          setCustomNameEn={setCustomNameEn}
          setExpandedAgent={setExpandedAgent}
          step3Checklist={step3Checklist}
        />
      )}

      {step === 4 && (!guild || unverified) && (
        <div role="status" className="text-sm text-[var(--warn-fg)]">
          {tr("서버와 채널을 확인해 주세요. 같은 이름의 채널이 있으면 목록에서 직접 선택하세요.", "Verify the server and channels. Select any same-name channel explicitly from the list.")}
          <button type="button" className="ml-2 underline" onClick={() => void fetchChannels()}>{tr("목록 다시 확인", "Reload list")}</button>
          {selectedGuild && !guild && guilds.length === 1 && <button type="button" className="ml-2 underline" onClick={() => setSelectedGuild(guilds[0].id)}>{guilds[0].name} {tr("선택", "Select")}</button>}
        </div>
      )}

      {step === 4 && (
        <Step4ChannelSetup
          {...stepProps}
          agents={agents}
          channelAssignments={channelAssignments}
          channelAssignmentsReady={channelAssignmentsReady}
          guild={guild}
          guilds={guilds}
          hasSelectedGuild={hasSelectedGuild}
          selectedGuild={selectedGuild}
          setChannelAssignments={setChannelAssignments}
          setSelectedGuild={setSelectedGuild}
          step4Checklist={step4Checklist}
        />
      )}

      {step === 5 && (
        <Step5OwnerConfirm
          {...stepProps}
          commandBotInfo={commandBotInfo}
          commandToken={commandToken}
          applySummary={applySummary}
          channelAssignments={channelAssignments}
          providerBots={providerBots}
          completing={completing}
          completionChecklist={completionChecklist}
          completionReady={completionReady}
          confirmRerunOverwrite={confirmRerunOverwrite}
          guilds={guilds}
          handleComplete={handleComplete}
          hasExistingSetup={hasExistingSetup}
          notifyToken={notifyToken}
          ownerId={ownerId}
          selectedGuild={selectedGuild}
          setConfirmRerunOverwrite={setConfirmRerunOverwrite}
          setOwnerId={setOwnerId}
          step5Checklist={step5Checklist}
        />
      )}
    </OnboardingWizardLayout>
  );
}
