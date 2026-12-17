// @vitest-environment happy-dom

import { act, cloneElement, createRef } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ProviderBotEntry, ProviderStatus } from "../onboardingDraft";
import { ONBOARDING_WIZARD_STYLES } from "./OnboardingWizardLayout";
import {
  Step2ProviderVerification,
  buildStep2OrbitModels,
  buildStep2ProviderStatusItems,
} from "./Step2ProviderVerification";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const ko = (k: string, _e: string) => k;
const en = (_k: string, e: string) => e;

describe("Step2ProviderVerification", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  it("maps real CLI install and sign-in states honestly without simulated providers or background timers", async () => {
    vi.useFakeTimers();

    const providerBots: ProviderBotEntry[] = [
      { provider: "claude", token: "tok-1", botInfo: null },
      { provider: "codex", token: "tok-2", botInfo: null },
    ];
    const providerStatuses: Record<string, ProviderStatus> = {
      claude: { installed: true, logged_in: true, version: "1.0.24" },
      codex: { installed: true, logged_in: false, version: "0.9.1" },
    };

    const statusItems = buildStep2ProviderStatusItems(
      ["claude", "codex"],
      providerStatuses,
      true,
      ko,
    );
    expect(statusItems.map((i) => ({ id: i.id, status: i.status, latencyMs: i.latencyMs, days: i.days }))).toEqual([
      { id: "claude", status: "operational", latencyMs: undefined, days: [] },
      { id: "codex", status: "degraded", latencyMs: undefined, days: [] },
    ]);

    expect(buildStep2ProviderStatusItems(["claude"], {}, true, ko)[0]?.status).toBe("unknown");

    const goToStep = vi.fn();
    const onCheckProviders = vi.fn(async () => undefined);
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    const verification = (
      <Step2ProviderVerification
        actionRow={ONBOARDING_WIZARD_STYLES.actionRow}
        borderLight={ONBOARDING_WIZARD_STYLES.borderLight}
        btnPrimary={ONBOARDING_WIZARD_STYLES.btnPrimary}
        btnSecondary={ONBOARDING_WIZARD_STYLES.btnSecondary}
        checkingProviders={false}
        providerBots={providerBots}
        goToStep={goToStep}
        isKo
        onCheckProviders={onCheckProviders}
        providerStatuses={providerStatuses}
        providersReady={false}
        step2Checklist={[
          { key: "c1", label: "Claude 준비", ok: true, detail: "설치·인증 완료" },
          { key: "c2", label: "Codex 로그인", ok: false, detail: "로그인 필요" },
        ]}
        stepBox={ONBOARDING_WIZARD_STYLES.stepBox}
        stepHeadingRef={createRef<HTMLHeadingElement>()}
        tr={ko}
      />
    );
    await act(async () => root.render(verification));

    const orbit = container.querySelector<HTMLElement>('[data-testid="step2-model-orbit"]');
    expect(orbit).not.toBeNull();
    expect(orbit?.querySelector(".aui-model-orbit")).not.toBeNull();
    const autoBtn = orbit?.querySelector<HTMLButtonElement>('button[aria-label="자동 회전 켜기"]');
    expect(autoBtn?.getAttribute("aria-pressed")).toBe("false");
    expect(orbit?.querySelector("output")?.textContent).toContain("Claude Code · 준비됨");

    const statusBoard = container.querySelector<HTMLElement>('[data-testid="step2-provider-status"]');
    expect(statusBoard).not.toBeNull();
    expect(statusBoard?.textContent).toContain("CLI 프로바이더 준비 현황");
    expect(statusBoard?.textContent).toContain("Claude Code");
    expect(statusBoard?.textContent).toContain("Codex CLI");
    expect(statusBoard?.textContent).not.toContain("Mistral");
    expect(statusBoard?.textContent).not.toContain("Bedrock");
    expect(statusBoard?.textContent).not.toMatch(/gemini/i);
    expect(statusBoard?.querySelector(".aui-provider-status-bar")).toBeNull();
    expect(statusBoard?.textContent).toContain("확인 필요 1 · 준비됨 1");
    expect(statusBoard?.textContent).not.toContain("Refresh in");

    await act(async () => {
      vi.advanceTimersByTime(60_000);
    });
    expect(onCheckProviders).not.toHaveBeenCalled();

    const buttons = Array.from(container.querySelectorAll("button"));
    const recheckBtn = buttons.find((b) => b.textContent?.trim() === "다시 확인");
    const continueBtn = buttons.find((b) => b.textContent?.trim() === "확인 없이 계속");
    expect(recheckBtn).toBeTruthy();
    expect(continueBtn).toBeTruthy();

    await act(async () => {
      recheckBtn!.click();
      continueBtn!.click();
    });
    expect(onCheckProviders).toHaveBeenCalledTimes(1);
    expect(goToStep).toHaveBeenCalledWith(3);

    const missingCodex = { ...providerStatuses, codex: { installed: false, logged_in: false } };
    expect(buildStep2ProviderStatusItems(["codex"], missingCodex, true, ko)[0]?.status).toBe("outage");
    await act(async () => root.render(cloneElement(verification, { providerStatuses: missingCodex })));
    expect(statusBoard?.textContent).toContain("미설치 1 · 준비됨 1");

    await act(async () => root.unmount());
  });

  it("localizes ModelOrbit and ProviderStatus copy in English and supports configured gemini CLI", async () => {
    const orbitModels = buildStep2OrbitModels(["gemini"], {}, false, en);
    expect(orbitModels[0]?.name).toBe("Gemini CLI · Pending check");

    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    await act(async () => {
      root.render(
        <Step2ProviderVerification
          actionRow={ONBOARDING_WIZARD_STYLES.actionRow}
          borderLight={ONBOARDING_WIZARD_STYLES.borderLight}
          btnPrimary={ONBOARDING_WIZARD_STYLES.btnPrimary}
          btnSecondary={ONBOARDING_WIZARD_STYLES.btnSecondary}
          checkingProviders={false}
          providerBots={[{ provider: "gemini", token: "tok-g", botInfo: null }]}
          goToStep={() => undefined}
          isKo={false}
          onCheckProviders={async () => undefined}
          providerStatuses={{ gemini: { installed: true, logged_in: true, version: "2.1.0" } }}
          providersReady={true}
          step2Checklist={[]}
          stepBox={ONBOARDING_WIZARD_STYLES.stepBox}
          stepHeadingRef={createRef<HTMLHeadingElement>()}
          tr={en}
        />,
      );
    });

    expect(container.textContent).toContain("AI Provider Verification");
    expect(container.textContent).toContain("CLI provider readiness");
    expect(container.textContent).toContain("Gemini CLI · Ready");
    expect(container.querySelector('button[aria-label="Previous item"]')).not.toBeNull();
    expect(container.querySelector('button[aria-label="Next item"]')).not.toBeNull();

    await act(async () => root.unmount());
  });
});
