import { clearOnboardingDraft } from "../onboardingDraft";
import { SettingsNotice } from "../settings/SettingsPrimitives";
import { StepStatusRail } from "./OnboardingWizardSections";
import { SetupFollowUp } from "./SetupFollowUp";
import { Step1BotConnection } from "./Step1BotConnection";
import { Step2ProviderVerification } from "./Step2ProviderVerification";
import { Step3AgentSelection } from "./Step3AgentSelection";
import { Step4ChannelSetup } from "./Step4ChannelSetup";
import { Step5OwnerConfirm } from "./Step5OwnerConfirm";

const BUTTON_CLASS =
  "inline-flex min-h-9 items-center justify-center gap-1.5 rounded-[var(--r-sm)] text-[13px] leading-5 font-medium disabled:cursor-not-allowed disabled:opacity-50 max-[899px]:min-h-11 pointer-coarse:min-h-11";

export const ONBOARDING_WIZARD_STYLES = {
  stepBox: "flex min-w-0 flex-col gap-7",
  inputStyle:
    "min-h-11 w-full min-w-0 rounded-[var(--r-sm)] border bg-[var(--bg-2)] px-3 py-2 text-[13.5px] text-[var(--fg)] placeholder:text-[var(--fg-muted)] max-[899px]:text-base pointer-coarse:text-base",
  btnPrimary: `${BUTTON_CLASS} border border-transparent bg-[var(--accent)] px-4 text-[var(--accent-ink)] hover:opacity-90`,
  btnSecondary: `${BUTTON_CLASS} border border-[var(--line)] bg-transparent px-4 text-[var(--fg)] hover:bg-[var(--bg-1)]`,
  btnSmall: `${BUTTON_CLASS} border border-[var(--line)] bg-transparent px-3 text-[var(--fg)] hover:bg-[var(--bg-1)]`,
  labelStyle: "block text-[13px] leading-5 font-medium text-[var(--fg)]",
  actionRow: "flex flex-wrap items-center justify-end gap-2",
  borderLight: "var(--line-soft)",
  borderInput: "var(--line)",
};

type OnboardingWizardLayoutProps = Record<string, any>;

export function OnboardingWizardLayout(props: OnboardingWizardLayoutProps) {
  const {
    addCustomAgent,
    agents,
    commandBotInfo,
    commandReady,
    commandToken,
    applySummary,
    channelAssignments,
    channelAssignmentsReady,
    checkProviders,
    checkingProviders,
    providerBots,
    providerBotsReady,
    completing,
    completionChecklist,
    completionReady,
    confirmRerunOverwrite,
    customDesc,
    customDescEn,
    customName,
    customNameEn,
    draftNoticeDetail,
    draftNoticeTitle,
    draftNoticeVisible,
    error,
    expandedAgent,
    chooseAgentKind,
    generateAiPrompt,
    generatingPrompt,
    goToStep,
    guild,
    guilds,
    handleComplete,
    hasExistingSetup,
    hasSelectedGuild,
    invitePermissions,
    isKo,
    makeInviteUrl,
    notifyBotInfo,
    notifyToken,
    onComplete,
    ownerId,
    resetDraft,
    removeAgent,
    selectTemplate,
    selectedGuild,
    selectedTemplate,
    setAgents,
    setCommandToken,
    setChannelAssignments,
    setProviderBots,
    setConfirmRerunOverwrite,
    setCustomDesc,
    setCustomDescEn,
    setCustomName,
    setCustomNameEn,
    setDraftNoticeVisible,
    setExpandedAgent,
    setItemRef,
    setNotifyToken,
    setOwnerId,
    setSelectedGuild,
    step,
    step1Checklist,
    step3Checklist,
    step4Checklist,
    step5Checklist,
    stepHeadingRef,
    stepStatusItems,
    styles,
    totalSteps,
    tr,
    validating,
    validateStep1,
  } = props;

  const {
    actionRow,
    borderInput,
    borderLight,
    btnPrimary,
    btnSecondary,
    btnSmall,
    inputStyle,
    labelStyle,
    stepBox,
  } = styles;
  const PERMS = invitePermissions;

  return (
    <div className="mx-auto flex w-full max-w-[560px] min-w-0 flex-col gap-6">
      <h1 className="sr-only">{tr(`AgentDesk 처음 설정 ${step}/${totalSteps}단계`, `AgentDesk setup, step ${step} of ${totalSteps}`)}</h1>
      <StepStatusRail items={stepStatusItems} isKo={isKo} setItemRef={setItemRef} />

      {draftNoticeVisible && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2 border-y border-[var(--line-soft)] py-3">
          <div className="min-w-[14rem] flex-1 break-keep">
            <div className="text-[13px] leading-5 font-medium text-[var(--fg)]">{draftNoticeTitle}</div>
            <div className="mt-0.5 text-xs leading-[18px] text-[var(--fg-muted)]">{draftNoticeDetail}</div>
          </div>
          <div className="flex flex-wrap gap-2">
            <button type="button" onClick={resetDraft} className={`${btnSmall} text-[var(--err)]!`}>
              {tr("처음부터", "Clear draft")}
            </button>
            <button type="button" onClick={() => setDraftNoticeVisible(false)} className={btnSmall}>
              {tr("이어서 하기", "Keep going")}
            </button>
          </div>
        </div>
      )}

      {error && (
        <div role="alert" className="rounded-[var(--r-sm)] bg-[var(--err-soft)] px-3 py-2.5 text-[13px] leading-5 break-keep text-[var(--err-fg)]">
          {error}
        </div>
      )}

      {step === 1 && (
        <Step1BotConnection
          actionRow={actionRow}
          commandBotInfo={commandBotInfo}
          commandReady={commandReady}
          commandToken={commandToken}
          borderInput={borderInput}
          borderLight={borderLight}
          btnPrimary={btnPrimary}
          btnSecondary={btnSecondary}
          btnSmall={btnSmall}
          providerBots={providerBots}
          providerBotsReady={providerBotsReady}
          goToStep={goToStep}
          inputStyle={inputStyle}
          makeInviteUrl={makeInviteUrl}
          notifyBotInfo={notifyBotInfo}
          notifyToken={notifyToken}
          permissions={PERMS}
          setCommandToken={setCommandToken}
          setProviderBots={setProviderBots}
          setNotifyToken={setNotifyToken}
          step1Checklist={step1Checklist}
          stepBox={stepBox}
          stepHeadingRef={stepHeadingRef}
          tr={tr}
          validating={validating}
          validateStep1={validateStep1}
        />
      )}

      {step === 2 && (
        <Step2ProviderVerification
          actionRow={actionRow}
          btnPrimary={btnPrimary}
          btnSecondary={btnSecondary}
          checkingProviders={checkingProviders}
          engineSetup={props.engineSetup}
          providerBots={providerBots}
          goToStep={goToStep}
          isKo={isKo}
          onCheckProviders={checkProviders}
          providerStatuses={props.providerStatuses}
          providersReady={props.providersReady}
          stepBox={stepBox}
          stepHeadingRef={stepHeadingRef}
          tr={tr}
        />
      )}

      {step === 3 && (
        <Step3AgentSelection
          actionRow={actionRow}
          addCustomAgent={addCustomAgent}
          agents={agents}
          borderInput={borderInput}
          btnPrimary={btnPrimary}
          btnSecondary={btnSecondary}
          btnSmall={btnSmall}
          customDesc={customDesc}
          customDescEn={customDescEn}
          customName={customName}
          customNameEn={customNameEn}
          expandedAgent={expandedAgent}
          chooseAgentKind={chooseAgentKind}
          generateAiPrompt={generateAiPrompt}
          generatingPrompt={generatingPrompt}
          goToStep={goToStep}
          inputStyle={inputStyle}
          labelStyle={labelStyle}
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
          stepBox={stepBox}
          stepHeadingRef={stepHeadingRef}
          tr={tr}
        />
      )}

      {step === 4 && (
        <Step4ChannelSetup
          actionRow={actionRow}
          agents={agents}
          borderInput={borderInput}
          btnPrimary={btnPrimary}
          btnSecondary={btnSecondary}
          channelAssignments={channelAssignments}
          channelAssignmentsReady={channelAssignmentsReady}
          goToStep={goToStep}
          guild={guild}
          guilds={guilds}
          hasSelectedGuild={hasSelectedGuild}
          inputStyle={inputStyle}
          labelStyle={labelStyle}
          selectedGuild={selectedGuild}
          setChannelAssignments={setChannelAssignments}
          setSelectedGuild={setSelectedGuild}
          step4Checklist={step4Checklist}
          stepBox={stepBox}
          stepHeadingRef={stepHeadingRef}
          tr={tr}
        />
      )}

      {step === 5 && (
        <Step5OwnerConfirm
          actionRow={actionRow}
          commandBotInfo={commandBotInfo}
          commandToken={commandToken}
          applySummary={applySummary}
          borderInput={borderInput}
          btnPrimary={btnPrimary}
          btnSecondary={btnSecondary}
          channelAssignments={channelAssignments}
          providerBots={providerBots}
          completing={completing}
          completionChecklist={completionChecklist}
          completionReady={completionReady}
          confirmRerunOverwrite={confirmRerunOverwrite}
          goToStep={goToStep}
          guilds={guilds}
          handleComplete={handleComplete}
          hasExistingSetup={hasExistingSetup}
          inputStyle={inputStyle}
          notifyToken={notifyToken}
          ownerId={ownerId}
          selectedGuild={selectedGuild}
          setConfirmRerunOverwrite={setConfirmRerunOverwrite}
          setOwnerId={setOwnerId}
          step5Checklist={step5Checklist}
          stepBox={stepBox}
          stepHeadingRef={stepHeadingRef}
          tr={tr}
        />
      )}

      {completionChecklist && props.engineSetup && !props.engineSetup.engine ? (
        <SettingsNotice tone="warn">
          {tr("터미널 엔진이 정해지지 않아 Claude·Codex 봇이 답하지 못할 수 있어요. 터미널에서 agentdesk doctor로 확인해 주세요.", "No terminal engine is set, so Claude and Codex bots may not answer. Check with agentdesk doctor in a terminal.")}
        </SettingsNotice>
      ) : null}
      {hasExistingSetup || completionChecklist ? (
        <SetupFollowUp channel={completionChecklist ? channelAssignments[0]?.channelName : undefined} inputStyle={inputStyle} button={btnSecondary} tr={tr} />
      ) : null}
      {completionChecklist ? (
        <div className={actionRow}>
          <button type="button"
            onClick={() => {
              clearOnboardingDraft();
              onComplete();
            }}
            className={btnPrimary}
          >
            {tr("대시보드로 돌아가기", "Return to dashboard")}
          </button>
        </div>
      ) : null}
    </div>
  );
}
