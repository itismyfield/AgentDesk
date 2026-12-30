// @vitest-environment happy-dom

import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { AppTweaksPanel } from "../src/app/AppTweaksPanel";
import type { AccentPreset, ThemePreference } from "../src/app/themePreferences";
import { SettingsOnboardingOverlay } from "../src/components/settings/SettingsOnboardingOverlay";

vi.mock("../src/components/OnboardingWizard", () => ({
  default: () => (
    <div data-testid="mock-onboarding-wizard">
      <input data-testid="onboarding-input" type="text" />
    </div>
  ),
}));

const tr = (ko: string, _en: string) => ko;

function mockMatchMedia(mobile: boolean) {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: vi.fn().mockImplementation((query: string) => ({
      matches: query.includes("max-width") ? mobile : !mobile,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  });
}

describe("Dashboard Round 1 — Multi-Viewport & Overlay Regressions", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    mockMatchMedia(false);
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    document.body.style.overflow = "";
  });

  it("portals SettingsOnboardingOverlay into document.body at z-[90], marks sibling body children inert, and blocks / keydown", async () => {
    const onClose = vi.fn();
    const windowBubbleKeySpy = vi.fn();
    window.addEventListener("keydown", windowBubbleKeySpy);

    try {
      await act(async () => {
        root.render(
          <div data-testid="settings-page-shell">
            <SettingsOnboardingOverlay isKo open onClose={onClose} tr={tr} />
          </div>,
        );
      });
      // Allow lazy OnboardingWizard chunk resolution inside Suspense
      await act(async () => {
        await Promise.resolve();
      });

      expect(container.querySelector('[role="dialog"]')).toBeNull();
      const portalDialog = document.body.querySelector<HTMLElement>(
        '[role="dialog"][aria-label="초기 설정"]',
      )!;
      expect(portalDialog).not.toBeNull();
      expect(portalDialog.parentElement).toBe(document.body);
      expect(portalDialog.className).toContain("z-[90]");
      expect(portalDialog.firstElementChild?.className).toContain("min-h-dvh");
      expect(container.inert).toBe(true);
      expect(document.body.style.overflow).toBe("hidden");

      const closeButton = portalDialog.querySelector("button")!;
      act(() => {
        closeButton.dispatchEvent(
          new KeyboardEvent("keydown", { key: "/", bubbles: true, cancelable: true }),
        );
      });
      expect(windowBubbleKeySpy).not.toHaveBeenCalled();

      const wizardInput = await vi.waitFor(() => {
        const input = portalDialog.querySelector<HTMLInputElement>('[data-testid="onboarding-input"]');
        expect(input).not.toBeNull();
        return input!;
      });
      act(() => {
        wizardInput.dispatchEvent(
          new KeyboardEvent("keydown", { key: "/", bubbles: true, cancelable: true }),
        );
      });
      expect(windowBubbleKeySpy).toHaveBeenCalledTimes(1);

      await act(async () => {
        root.render(
          <div data-testid="settings-page-shell">
            <SettingsOnboardingOverlay isKo open={false} onClose={onClose} tr={tr} />
          </div>,
        );
      });
      expect(container.inert).toBe(false);
      expect(document.body.style.overflow).toBe("");
    } finally {
      window.removeEventListener("keydown", windowBubbleKeySpy);
    }
  });

  it("moves focus inside AppTweaksPanel on open and restores focus to trigger button on close and Escape", async () => {
    function Harness() {
      const [open, setOpen] = useState(false);
      const [theme, setTheme] = useState<ThemePreference>("dark");
      const [accent, setAccent] = useState<AccentPreset>("indigo");
      return (
        <div>
          <button
            type="button"
            data-testid="tweaks-trigger"
            onClick={() => setOpen(true)}
          >
            화면 꾸미기
          </button>
          {open ? (
            <AppTweaksPanel
              accentPreset={accent}
              isKo
              popoverZIndex={60}
              setAccentPreset={setAccent}
              setShowTweaksPanel={setOpen}
              setThemePreference={setTheme}
              themePreference={theme}
            />
          ) : null}
        </div>
      );
    }

    await act(async () => {
      root.render(<Harness />);
    });

    const trigger = container.querySelector<HTMLButtonElement>('[data-testid="tweaks-trigger"]')!;
    trigger.focus();
    expect(document.activeElement).toBe(trigger);

    await act(async () => {
      trigger.click();
    });

    const panel = container.querySelector<HTMLElement>('[data-testid="tweaks-panel"]')!;
    expect(panel).not.toBeNull();
    expect(panel.contains(document.activeElement)).toBe(true);
    expect((document.activeElement as HTMLElement).getAttribute("data-theme-option")).toBe("dark");

    await act(async () => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });

    expect(container.querySelector('[data-testid="tweaks-panel"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);

    await act(async () => {
      trigger.click();
    });
    const closeBtn = container.querySelector<HTMLButtonElement>('button[aria-label="패널 닫기"]')!;
    await act(async () => {
      closeBtn.click();
    });
    expect(container.querySelector('[data-testid="tweaks-panel"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });
});
