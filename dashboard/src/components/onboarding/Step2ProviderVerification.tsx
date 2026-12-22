import { useMemo, type RefObject } from "react";

import { Cap, StatusDot, toneText, type DotTone } from "../common/KitPrimitives";
import type { ProviderBotEntry, ProviderStatus } from "../onboardingDraft";
import {
  providerCliName,
  providerInstallHint,
  providerLoginCommand,
  providerLoginHint,
} from "./providerConfig";
import { StepIntro } from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

interface Step2ProviderVerificationProps {
  actionRow: string;
  btnPrimary: string;
  btnSecondary: string;
  checkingProviders: boolean;
  providerBots: ProviderBotEntry[];
  goToStep: (step: number) => void;
  isKo: boolean;
  onCheckProviders: () => Promise<void>;
  providerStatuses: Record<string, ProviderStatus>;
  providersReady: boolean;
  stepBox: string;
  stepHeadingRef: RefObject<HTMLHeadingElement | null>;
  tr: Tr;
}

export interface CliReadiness {
  id: ProviderBotEntry["provider"];
  name: string;
  state: "ready" | "sign-in" | "missing" | "unchecked";
  tone: DotTone;
  label: string;
  version?: string;
  steps: string[];
}

export function buildCliReadiness(
  providers: ProviderBotEntry["provider"][],
  providerStatuses: Record<string, ProviderStatus>,
  isKo: boolean,
  tr: Tr,
): CliReadiness[] {
  return providers.map((provider) => {
    const entry = providerStatuses[provider];
    const base = { id: provider, name: providerCliName(provider), version: entry?.version ?? undefined, steps: [] as string[] };
    if (!entry) return { ...base, state: "unchecked", tone: "neutral", label: tr("확인 전", "Not checked") };
    if (!entry.installed) return {
      ...base, state: "missing", tone: "err", label: tr("설치되지 않음", "Not installed"),
      steps: [providerInstallHint(provider, isKo), providerLoginHint(provider, isKo)],
    };
    if (!entry.logged_in) return {
      ...base, state: "sign-in", tone: "warn", label: tr("로그인 필요", "Login required"),
      steps: [`${tr("터미널에서 실행:", "Run in terminal:")} ${providerLoginCommand(provider)}`],
    };
    return { ...base, state: "ready", tone: "ok", label: tr("준비됨", "Ready") };
  });
}

export function Step2ProviderVerification({
  actionRow,
  btnPrimary,
  btnSecondary,
  checkingProviders,
  providerBots,
  goToStep,
  isKo,
  onCheckProviders,
  providerStatuses,
  providersReady,
  stepBox,
  stepHeadingRef,
  tr,
}: Step2ProviderVerificationProps) {
  const rows = useMemo(
    () => buildCliReadiness([...new Set(providerBots.map((bot) => bot.provider))], providerStatuses, isKo, tr),
    [providerBots, providerStatuses, isKo, tr],
  );

  return (
    <div className={stepBox}>
      <StepIntro headingRef={stepHeadingRef} title={tr("AI 프로바이더 확인", "AI Provider Verification")}>
        {tr(
          "에이전트가 일하려면 이 컴퓨터의 터미널에서 AI 도구에 로그인돼 있어야 해요.",
          "Agents need the AI provider CLI to be installed and logged in on this machine.",
        )}
      </StepIntro>

      <ul data-testid="step2-provider-status" aria-label={tr("CLI 준비 상태", "CLI provider readiness")} aria-live="polite" className="m-0 list-none border-t border-[var(--line-soft)] p-0">
        {rows.map((row) => (
          <li key={row.id} data-state={row.state} className="flex min-w-0 items-start gap-3 border-b border-[var(--line-soft)] py-3.5">
            <StatusDot tone={checkingProviders ? "neutral" : row.tone} className="mt-[7px]" />
            <span className="block min-w-0 flex-1 leading-5">
              <span className="text-[13.5px] leading-5 font-medium text-[var(--fg)]">{row.name}</span>
              {row.version ? <Cap className="ml-2">{row.version}</Cap> : null}
              {checkingProviders ? null : row.steps.map((line) => (
                <Cap key={line} className="mt-0.5 block leading-[18px] [overflow-wrap:anywhere]">{line}</Cap>
              ))}
            </span>
            <span className="shrink-0 text-[13px] leading-5 text-[var(--fg-dim)]" style={{ color: checkingProviders ? undefined : toneText(row.tone) }}>
              {checkingProviders ? tr("확인 중…", "Checking...") : row.label}
            </span>
          </li>
        ))}
      </ul>

      <div className="flex min-w-0 flex-col gap-3">
        <div className={actionRow}>
          <button type="button" onClick={() => goToStep(1)} className={`${btnSecondary} mr-auto`}>
            {tr("이전", "Back")}
          </button>
          <button type="button" onClick={() => void onCheckProviders()} disabled={checkingProviders} className={btnSecondary}>
            {tr("다시 확인", "Re-check")}
          </button>
          <button type="button" onClick={() => goToStep(3)} className={providersReady ? btnPrimary : btnSecondary}>
            {providersReady ? tr("다음", "Next") : tr("확인 없이 계속", "Continue anyway")}
          </button>
        </div>
        {!providersReady ? (
          <Cap className="leading-[18px] break-keep">
            {tr(
              "먼저 넘어가도 되지만, 설치와 로그인이 끝나야 마지막 단계에서 설정을 마칠 수 있어요.",
              "If installation or login is still missing, Step 5 cannot complete. Continue only if you want to prepare the rest of the setup first.",
            )}
          </Cap>
        ) : null}
      </div>
    </div>
  );
}
