import type { ReactNode } from "react";
import { clearOnboardingDraft } from "../onboardingDraft";
import { SettingsNotice } from "../settings/SettingsPrimitives";
import { actionRow, btnPrimary, btnSmall, StepStatusRail, type StepStatusItem } from "./OnboardingWizardSections";
import { SetupFollowUp } from "./SetupFollowUp";

interface OnboardingWizardLayoutProps {
  step: number;
  stepStatusItems: StepStatusItem[];
  setItemRef: (step: number, node: HTMLDivElement | null) => void;
  isKo: boolean;
  tr: (ko: string, en: string) => string;
  error: string;
  draft: { title: string; detail: string; reset: () => void; dismiss: () => void } | null;
  hasExistingSetup: boolean;
  completion: { engineSetup: { engine: string | null } | null; channel?: string; onComplete: () => void } | null;
  children: ReactNode;
}

export function OnboardingWizardLayout({
  step, stepStatusItems, setItemRef, isKo, tr, error, draft, hasExistingSetup, completion, children,
}: OnboardingWizardLayoutProps) {
  const totalSteps = stepStatusItems.length;

  return (
    <div className="mx-auto flex w-full max-w-[560px] min-w-0 flex-col gap-6">
      <h1 className="sr-only">{tr(`AgentDesk 처음 설정 ${step}/${totalSteps}단계`, `AgentDesk setup, step ${step} of ${totalSteps}`)}</h1>
      <StepStatusRail items={stepStatusItems} isKo={isKo} setItemRef={setItemRef} />

      {draft && (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2 border-y border-[var(--line-soft)] py-3">
          <div className="min-w-[14rem] flex-1 break-keep">
            <div className="text-[13px] leading-5 font-medium text-[var(--fg)]">{draft.title}</div>
            <div className="mt-0.5 text-xs leading-[18px] text-[var(--fg-muted)]">{draft.detail}</div>
          </div>
          <div className="flex flex-wrap gap-2">
            <button type="button" onClick={draft.reset} className={`${btnSmall} text-[var(--err)]!`}>
              {tr("처음부터", "Clear draft")}
            </button>
            <button type="button" onClick={draft.dismiss} className={btnSmall}>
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

      {children}

      {completion?.engineSetup && !completion.engineSetup.engine ? (
        <SettingsNotice tone="warn">
          {tr("터미널 엔진이 정해지지 않아 Claude·Codex 봇이 답하지 못할 수 있어요. 터미널에서 agentdesk doctor로 확인해 주세요.", "No terminal engine is set, so Claude and Codex bots may not answer. Check with agentdesk doctor in a terminal.")}
        </SettingsNotice>
      ) : null}
      {hasExistingSetup || completion ? (
        <SetupFollowUp channel={completion?.channel} tr={tr} />
      ) : null}
      {completion ? (
        <div className={actionRow}>
          <button type="button"
            onClick={() => {
              clearOnboardingDraft();
              completion.onComplete();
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
