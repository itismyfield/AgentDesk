import { useMemo, type ReactNode, type RefObject } from "react";

import { ModelOrbit, defaultOrbitModels, type OrbitModel } from "../../kit/illustrations/model-orbit";
import {
  AnthropicMark,
  GeminiColorMark,
  OpenaiMark,
  ProviderStatus,
  type ProviderDay,
  type ProviderHealth,
  type ProviderIncident,
  type ProviderStatusItem,
} from "../../kit/pro/provider-status";
import type { CommandBotEntry, ProviderStatus as OnboardingProviderStatus } from "../onboardingDraft";
import {
  providerCliName,
  providerInstallHint,
  providerLabel,
  providerLoginCommand,
  providerLoginHint,
} from "./providerConfig";
import { ChecklistPanel, type ChecklistItem } from "./OnboardingWizardSections";

type Tr = (ko: string, en: string) => string;

interface Step2ProviderVerificationProps {
  actionRow: string;
  borderLight: string;
  btnPrimary: string;
  btnSecondary: string;
  checkingProviders: boolean;
  commandBots: CommandBotEntry[];
  goToStep: (step: number) => void;
  isKo: boolean;
  onCheckProviders: () => Promise<void>;
  providerStatuses: Record<string, OnboardingProviderStatus>;
  providersReady: boolean;
  step2Checklist: ChecklistItem[];
  stepBox: string;
  stepHeadingRef: RefObject<HTMLHeadingElement | null>;
  tr: Tr;
}

const KST_OFFSET_MS = 9 * 60 * 60 * 1000;
const todayKstIso = (nowMs = Date.now()) => new Date(nowMs + KST_OFFSET_MS).toISOString().slice(0, 10);
const orbitSpecById = (id: string) => defaultOrbitModels.find((item) => item.id === id);

function providerStatusMark(provider: CommandBotEntry["provider"]): ReactNode {
  if (provider === "claude") return <AnthropicMark />;
  if (provider === "codex") return <OpenaiMark />;
  if (provider === "gemini") return <GeminiColorMark />;
  return <span className="text-[11px] font-semibold leading-none">{providerLabel(provider).slice(0, 2).toUpperCase()}</span>;
}

const ROLE_ORBIT_DEFS: ReadonlyArray<{ id: string; ko: string; en: string }> = [
  { id: "builder", ko: "구현 역할 · Builder", en: "Builder · Implementation" },
  { id: "reviewer", ko: "리뷰 역할 · Reviewer", en: "Reviewer · Code Review" },
  { id: "planner", ko: "설계 역할 · Planner", en: "Planner · Architecture" },
  { id: "verify", ko: "검증 역할 · Verify", en: "Verify · QA Gate" },
];

export function buildStep2OrbitModels(
  providers: CommandBotEntry["provider"][],
  providerStatuses: Record<string, OnboardingProviderStatus>,
  checkingProviders: boolean,
  tr: Tr,
): OrbitModel[] {
  if (providers.length === 0) return [];
  const relaySpec = orbitSpecById("relay");
  const runtimeSpec = orbitSpecById("runtime");

  const providerNodes: OrbitModel[] = providers.map((provider, index) => {
    const status = providerStatuses[provider];
    const baseSpec = index % 2 === 0 ? relaySpec : runtimeSpec;
    const stateLabel = checkingProviders
      ? tr("확인 중", "Checking")
      : !status
        ? tr("점검 대기", "Pending check")
        : !status.installed
          ? tr("미설치", "Not installed")
          : !status.logged_in
            ? tr("로그인 필요", "Login required")
            : tr("준비됨", "Ready");
    const color = status?.installed && status.logged_in
      ? "#62d697"
      : status && !status.installed
        ? "#e05a67"
        : status && !status.logged_in
          ? "#d99b26"
          : "#559bc2";
    return { id: `provider-${provider}`, name: `${providerCliName(provider)} · ${stateLabel}`, d: baseSpec?.d, viewBox: baseSpec?.viewBox, color };
  });

  const roleNodes: OrbitModel[] = ROLE_ORBIT_DEFS.map((role) => {
    const spec = orbitSpecById(role.id);
    return { id: `role-${role.id}`, name: tr(role.ko, role.en), d: spec?.d, viewBox: spec?.viewBox, color: spec?.color };
  });

  return [...providerNodes, ...roleNodes];
}

export function buildStep2ProviderStatusItems(
  providers: CommandBotEntry["provider"][],
  providerStatuses: Record<string, OnboardingProviderStatus>,
  isKo: boolean,
  tr: Tr,
  nowMs?: number,
): ProviderStatusItem[] {
  const dateIso = todayKstIso(nowMs);

  return providers.map((provider) => {
    const entry = providerStatuses[provider];
    const cliName = providerCliName(provider);
    let status: ProviderHealth = "degraded";
    let detail = tr("점검 대기 · 다시 확인을 눌러 점검하세요", "Pending check · run Re-check");
    let days: ProviderDay[] = [];
    let incident: ProviderIncident | undefined;

    if (entry) {
      if (!entry.installed) {
        status = "outage";
        detail = tr("설치되지 않음", "Not installed");
        const installMsg = providerInstallHint(provider, isKo);
        const loginMsg = providerLoginHint(provider, isKo);
        days = [{ date: dateIso, uptime: 0, status: "outage", note: installMsg }];
        incident = {
          id: `step2-install-${provider}`,
          title: tr(`${cliName} CLI 설치 필요`, `${cliName} CLI installation required`),
          startedAt: tr("호스트 CLI 점검 결과", "Host CLI check"),
          updates: [{ stage: "identified", at: tr("설치·인증 안내", "Setup guide"), message: `${installMsg} · ${loginMsg}` }],
        };
      } else if (!entry.logged_in) {
        status = "degraded";
        detail = (entry.version ? `${entry.version} · ` : "") + tr("로그인 필요", "Login required");
        const cmd = providerLoginCommand(provider);
        days = [{ date: dateIso, uptime: 50, status: "degraded", note: `${tr("터미널 로그인:", "Terminal login:")} ${cmd}` }];
        incident = {
          id: `step2-login-${provider}`,
          title: tr(`${cliName} 터미널 인증 필요`, `${cliName} terminal sign-in required`),
          startedAt: entry.version ? `${tr("설치됨", "Installed")} (${entry.version})` : tr("설치 확인됨", "CLI installed"),
          updates: [{ stage: "monitoring", at: tr("로그인 명령", "Login command"), message: `${tr("터미널에서 실행:", "Run in terminal:")} ${cmd}` }],
        };
      } else {
        status = "operational";
        detail = (entry.version ? `${entry.version} · ` : "") + tr("설치·로그인 확인됨", "Installed & logged in");
        days = [{ date: dateIso, uptime: 100, status: "operational", note: detail }];
      }
    }

    return { id: provider, name: cliName, mark: providerStatusMark(provider), detail, status, latencyMs: 0, days, incident };
  });
}

export function Step2ProviderVerification({
  actionRow,
  borderLight,
  btnPrimary,
  btnSecondary,
  checkingProviders,
  commandBots,
  goToStep,
  isKo,
  onCheckProviders,
  providerStatuses,
  providersReady,
  step2Checklist,
  stepBox,
  stepHeadingRef,
  tr,
}: Step2ProviderVerificationProps) {
  const providers = useMemo(() => [...new Set(commandBots.map((bot) => bot.provider))], [commandBots]);
  const orbitModels = useMemo(
    () => buildStep2OrbitModels(providers, providerStatuses, checkingProviders, tr),
    [providers, providerStatuses, checkingProviders, tr],
  );
  const statusItems = useMemo(
    () => buildStep2ProviderStatusItems(providers, providerStatuses, isKo, tr),
    [providers, providerStatuses, isKo, tr],
  );
  const orbitLabels = useMemo(() => ({
    prev: tr("이전 항목", "Previous item"),
    next: tr("다음 항목", "Next item"),
    autoPlay: tr("자동 회전 켜기", "Start auto-rotate"),
    pause: tr("자동 회전 일시정지", "Pause auto-rotate"),
    empty: tr("연결된 실행 프로바이더가 없습니다", "No command providers configured"),
    emptyReadout: tr("프로바이더 없음", "No provider"),
    dragHint: tr("좌우로 끌거나 화살표 키와 아래 버튼으로 궤도를 회전할 수 있습니다", "Drag sideways or use the arrow keys and buttons below to rotate the orbit"),
    numbers: true,
  }), [tr]);

  const hasAnyChecked = providers.some((provider) => Boolean(providerStatuses[provider]));

  return (
    <div className={stepBox} style={{ borderColor: borderLight }}>
      <div>
        <h2
          ref={stepHeadingRef}
          tabIndex={-1}
          className="text-base font-semibold outline-none"
          style={{ color: "var(--th-text-heading)" }}
        >
          {tr("AI 프로바이더 확인", "AI Provider Verification")}
        </h2>
        <p className="mt-1 text-xs leading-5" style={{ color: "var(--th-text-muted)" }}>
          {tr(
            "에이전트가 작업하려면 터미널에서 AI 프로바이더에 로그인되어 있어야 합니다.",
            "Agents need the AI provider CLI to be installed and logged in on this machine.",
          )}
        </p>
      </div>

      <div
        data-testid="step2-model-orbit"
        className="w-full min-w-0 overflow-hidden rounded-xl border border-[var(--th-border-subtle)] bg-[var(--th-overlay-subtle)] p-2 sm:p-3"
      >
        <ModelOrbit
          models={orbitModels}
          autoRotate={false}
          labels={orbitLabels}
          label={tr("중앙 AgentDesk 허브와 연결된 프로바이더 및 에이전트 역할 궤도", "Provider CLIs and agent role tiles orbiting the central AgentDesk hub")}
          caption={tr("AgentDesk 허브 · 검증된 로컬 CLI 프로바이더 위로 역할 에이전트가 배정됩니다", "AgentDesk Hub · Role agents run over verified local CLI providers")}
        />
      </div>

      {providers.length > 0 ? (
        <div data-testid="step2-provider-status" className="w-full min-w-0">
          <ProviderStatus
            providers={statusItems}
            loading={checkingProviders && !hasAnyChecked}
            refreshInterval={null}
            onRefresh={async () => { await onCheckProviders(); }}
            title={tr("CLI 프로바이더 준비 현황", "CLI provider readiness")}
            footnote={tr(
              "로컬 CLI 설치·인증 점검 요약입니다(외부 API 지연시간·30일 가동 이력은 온보딩에서 수집하지 않아 0 ms로 표시됩니다).",
              "Local CLI install and sign-in summary (external API latency and 30-day history are not collected during onboarding).",
            )}
            notice={checkingProviders ? tr("프로바이더 CLI 상태를 확인하고 있습니다.", "Checking provider CLI status.") : undefined}
          />
        </div>
      ) : null}

      <div className="space-y-3">
        {providers.map((provider) => {
          const status = providerStatuses[provider];
          const name = providerCliName(provider);
          return (
            <div key={provider} className="rounded-lg p-4 border space-y-2" style={{ borderColor: borderLight }}>
              <div className="flex items-center gap-3">
                <span className="text-sm font-medium" style={{ color: "var(--th-text-heading)" }}>{name}</span>
                {checkingProviders && (
                  <span className="text-xs animate-pulse" style={{ color: "var(--th-text-muted)" }}>
                    {tr("확인 중...", "Checking...")}
                  </span>
                )}
              </div>

              {status && !checkingProviders && (
                <div className="space-y-1">
                  <div className="flex items-center gap-2 text-sm">
                    <span>{status.installed ? "OK" : "NO"}</span>
                    <span style={{ color: status.installed ? "var(--th-accent-success)" : "var(--th-accent-danger)" }}>
                      {status.installed
                        ? tr("설치됨", "Installed") + (status.version ? ` (${status.version})` : "")
                        : tr("설치되지 않음", "Not installed")}
                    </span>
                  </div>
                  {status.installed && (
                    <div className="flex items-center gap-2 text-sm">
                      <span>{status.logged_in ? "OK" : "!"}</span>
                      <span style={{ color: status.logged_in ? "var(--th-accent-success)" : "var(--th-badge-amber-text)" }}>
                        {status.logged_in
                          ? tr("로그인됨", "Logged in")
                          : tr("로그인 필요", "Login required")}
                      </span>
                    </div>
                  )}
                </div>
              )}

              {status && !status.installed && (
                <div className="rounded-lg p-3 text-xs space-y-1" style={{ backgroundColor: "rgba(251,191,36,0.08)" }}>
                  <div style={{ color: "var(--th-badge-amber-text)" }}>
                    {providerInstallHint(provider, isKo)}
                  </div>
                  <div style={{ color: "var(--th-text-muted)" }}>
                    {providerLoginHint(provider, isKo)}
                  </div>
                </div>
              )}

              {status && status.installed && !status.logged_in && (
                <div className="rounded-lg p-3 text-xs" style={{ backgroundColor: "rgba(251,191,36,0.08)" }}>
                  <div style={{ color: "var(--th-badge-amber-text)" }}>
                    {tr("터미널에서 로그인하세요:", "Login in terminal:")}
                    <code
                      className="ml-2 px-1.5 py-0.5 rounded"
                      style={{ background: "color-mix(in srgb, var(--th-bg-surface) 94%, transparent)" }}
                    >
                      {providerLoginCommand(provider)}
                    </code>
                  </div>
                </div>
              )}
            </div>
          );
        })}
      </div>

      <ChecklistPanel title={tr("Step 2 체크리스트", "Step 2 checklist")} items={step2Checklist} />

      <div className={actionRow}>
        <button type="button" onClick={() => goToStep(1)} className={btnSecondary} style={{ borderColor: "var(--th-border-subtle)" }}>
          {tr("이전", "Back")}
        </button>
        <button type="button" onClick={() => void onCheckProviders()} disabled={checkingProviders} className={btnSecondary} style={{ borderColor: "var(--th-border-subtle)" }}>
          {tr("다시 확인", "Re-check")}
        </button>
        <button type="button"
          onClick={() => goToStep(3)}
          className={providersReady ? btnPrimary : btnSecondary}
          style={providersReady ? undefined : { borderColor: "var(--th-border-subtle)" }}
        >
          {providersReady ? tr("다음", "Next") : tr("확인 없이 계속", "Continue anyway")}
        </button>
      </div>
      {!providersReady ? (
        <p className="text-xs leading-5" style={{ color: "var(--th-badge-amber-text)" }}>
          {tr(
            "CLI 설치나 로그인이 안 된 상태로 넘어가면 Step 5에서 완료할 수 없습니다. 지금은 역할 구성만 먼저 이어서 준비하는 용도입니다.",
            "If installation or login is still missing, Step 5 cannot complete. Continue only if you want to prepare the rest of the setup first.",
          )}
        </p>
      ) : null}
    </div>
  );
}
