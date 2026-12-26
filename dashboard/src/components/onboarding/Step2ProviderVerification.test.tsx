// @vitest-environment happy-dom

import { act, cloneElement, createRef } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ProviderBotEntry, ProviderStatus } from "../onboardingDraft";
import { ONBOARDING_WIZARD_STYLES } from "./OnboardingWizardLayout";
import {
  Step2ProviderVerification,
  buildCliReadiness,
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
      claude: { installed: true, logged_in: true, version: "1.0.24", install: { kind: "open", value: "https://example.test/claude" }, login: "claude login" },
      codex: { installed: true, logged_in: false, version: "0.9.1", install: { kind: "run", value: "fixture-install" }, login: "codex login" },
    };

    const readiness = buildCliReadiness(["claude", "codex"], providerStatuses, ko);
    expect(readiness.map((row) => [row.id, row.state, row.tone, row.label])).toEqual([
      ["claude", "ready", "ok", "준비됨"],
      ["codex", "sign-in", "warn", "로그인 필요"],
    ]);
    expect(buildCliReadiness(["claude"], {}, ko)[0]).toMatchObject({ state: "unchecked", tone: "neutral", label: "확인 전" });
    expect(buildCliReadiness(["claude"], { claude: { installed: true, logged_in: true } }, ko)[0].state).toBe("unchecked");

    const goToStep = vi.fn();
    const onCheckProviders = vi.fn(async () => undefined);
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    const verification = (
      <Step2ProviderVerification
        actionRow={ONBOARDING_WIZARD_STYLES.actionRow}
        btnPrimary={ONBOARDING_WIZARD_STYLES.btnPrimary}
        btnSecondary={ONBOARDING_WIZARD_STYLES.btnSecondary}
        checkingProviders={false}
        providerBots={providerBots}
        goToStep={goToStep}
        onCheckProviders={onCheckProviders}
        providerStatuses={providerStatuses}
        providersReady={false}
        stepBox={ONBOARDING_WIZARD_STYLES.stepBox}
        stepHeadingRef={createRef<HTMLHeadingElement>()}
        tr={ko}
      />
    );
    await act(async () => root.render(verification));

    const list = container.querySelector<HTMLElement>('[data-testid="step2-provider-status"]')!;
    const rows = () => [...list.querySelectorAll("li")].map((row) => [row.dataset.state, row.textContent]);
    expect(rows()).toEqual([
      ["ready", "Claude Code1.0.24준비됨"],
      ["sign-in", "Codex CLI0.9.1터미널에서 실행: codex login로그인 필요"],
    ]);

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

    const missingCodex = { ...providerStatuses, codex: { ...providerStatuses.codex, installed: false, logged_in: false } };
    expect(buildCliReadiness(["codex"], missingCodex, ko)[0]).toMatchObject({ state: "missing", tone: "err" });
    await act(async () => root.render(cloneElement(verification, { providerStatuses: missingCodex })));
    expect(rows()[1][0]).toBe("missing");
    expect(rows()[1][1]).toContain("설치되지 않음");
    expect(rows()[1][1]).toContain("fixture-install");
    await act(async () => root.render(cloneElement(verification, {
      providerStatuses: { ...missingCodex, codex: { ...missingCodex.codex, install: { kind: "open", value: "https://example.test/provider" } } },
    })));
    expect(list.querySelector('a[href="https://example.test/provider"]')).not.toBeNull();

    await act(async () => root.render(cloneElement(verification, { checkingProviders: true })));
    expect(list.textContent).toContain("확인 중…");
    expect(list.textContent).not.toContain("준비됨");
    expect(recheckBtn!.disabled).toBe(true);

    await act(async () => root.unmount());
  });

  it("localizes the CLI list in English and supports a configured agy CLI", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    await act(async () => {
      root.render(
        <Step2ProviderVerification
          actionRow={ONBOARDING_WIZARD_STYLES.actionRow}
          btnPrimary={ONBOARDING_WIZARD_STYLES.btnPrimary}
          btnSecondary={ONBOARDING_WIZARD_STYLES.btnSecondary}
          checkingProviders={false}
          providerBots={[{ provider: "antigravity", token: "tok-g", botInfo: null }]}
          goToStep={() => undefined}
          onCheckProviders={async () => undefined}
          providerStatuses={{ antigravity: { installed: true, logged_in: true, version: "1.6.4", install: { kind: "open", value: "https://example.test/agy" }, login: "agy login" } }}
          providersReady={true}
          stepBox={ONBOARDING_WIZARD_STYLES.stepBox}
          stepHeadingRef={createRef<HTMLHeadingElement>()}
          tr={en}
        />,
      );
    });

    expect(container.textContent).toContain("AI Provider Verification");
    const list = container.querySelector('[aria-label="CLI provider readiness"]')!;
    expect(list.textContent).toBe("Antigravity CLI1.6.4Ready");

    await act(async () => root.unmount());
  });
});
