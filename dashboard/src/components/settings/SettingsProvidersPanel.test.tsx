// @vitest-environment happy-dom

import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { payloadContainsSecrets, type ProviderAuthProvider } from "./SettingsProvidersModel";
import {
  SettingsProvidersPanel,
  buildSettingsProviderKeysState,
  buildSettingsProviderStatusItems,
} from "./SettingsProvidersPanel";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const ko = (k: string, _e: string) => k;
const en = (_k: string, e: string) => e;

const SAMPLE_PROVIDERS: ProviderAuthProvider[] = [
  {
    id: "claude",
    default_home: "~/.claude",
    primary_profile_id: "default",
    accounts: [
      {
        id: "default",
        home: "~/.claude",
        bound_agents: ["builder"],
        usage: { buckets: [{ name: "5h", utilization: 35 }] },
      },
    ],
  },
  {
    id: "codex",
    default_home: "~/.codex",
    primary_profile_id: "work",
    accounts: [
      {
        id: "default",
        home: "~/.codex",
        usage: { buckets: [{ name: "5h", utilization: 20 }] },
      },
      {
        id: "work",
        home: "~/.adk/profiles/codex/work",
        bound_agents: ["reviewer"],
        usage: { buckets: [{ name: "5h", utilization: 82 }] },
      },
    ],
  },
];

describe("SettingsProvidersPanel", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  it("derives ProviderStatus and read-only masked ProviderKeys without holding raw secrets", () => {
    const statusItems = buildSettingsProviderStatusItems(
      SAMPLE_PROVIDERS,
      75,
      90,
      ko,
      Date.UTC(2026, 11, 1, 0, 0, 0),
    );
    expect(statusItems.map((s) => ({ id: s.id, status: s.status, latencyMs: s.latencyMs }))).toEqual([
      { id: "claude", status: "operational", latencyMs: 0 },
      { id: "codex", status: "degraded", latencyMs: 0 },
    ]);

    const keyState = buildSettingsProviderKeysState(SAMPLE_PROVIDERS, ko);
    expect(keyState.providerIds).toEqual(["anthropic", "openai"]);
    expect(keyState.keys).toEqual([
      {
        provider: "anthropic",
        status: "connected",
        last4: "cli",
        lastUsedAt: "프로필 1개 · 기본 슬롯",
      },
      {
        provider: "openai",
        status: "connected",
        last4: "work",
        lastUsedAt: "프로필 2개 · 기본: work",
      },
    ]);
    expect(payloadContainsSecrets(keyState)).toBe(false);
    for (const k of keyState.keys) {
      expect(k.value).toBeUndefined();
    }
  });

  it("renders ProviderStatus and ProviderKeys summary with disabled reveal/copy and zero auto-polling timers", async () => {
    vi.useFakeTimers();
    const reload = vi.fn(() => undefined);
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    await act(async () => {
      root.render(
        <SettingsProvidersPanel
          accounts={{
            providers: SAMPLE_PROVIDERS,
            loading: false,
            error: null,
            pendingLogin: null,
            startingProviderId: null,
            removingAccountKey: null,
            reload,
            addAccount: async () => undefined,
            completeLogin: async () => undefined,
            removeAccount: async () => undefined,
            setPrimary: async () => undefined,
          }}
          warningPct={75}
          dangerPct={90}
          tr={ko}
        />,
      );
    });

    const summary = container.querySelector<HTMLElement>('[data-testid="settings-providers-summary"]');
    expect(summary).not.toBeNull();

    const statusKit = container.querySelector<HTMLElement>('[data-testid="settings-provider-status-kit"]');
    expect(statusKit?.textContent).toContain("프로바이더 가용 상태");
    expect(statusKit?.textContent).not.toContain("Refresh in");

    const keysKit = container.querySelector<HTMLElement>('[data-testid="settings-provider-keys-kit"]');
    expect(keysKit?.textContent).toContain("인증 슬롯 연결 현황 (읽기 전용)");
    expect(keysKit?.textContent).toContain("sk-ant-");
    expect(keysKit?.textContent).toContain("••••");
    expect(keysKit?.textContent).not.toContain("harbor");

    // Every desktop + mobile reveal/copy button stays disabled because raw `value` is omitted
    const revealButtons = Array.from(
      keysKit?.querySelectorAll<HTMLButtonElement>('button[aria-label^="Reveal the "]') ?? [],
    );
    const copyButtons = Array.from(
      keysKit?.querySelectorAll<HTMLButtonElement>('button[aria-label^="Copy the "]') ?? [],
    );
    expect(revealButtons.length).toBeGreaterThanOrEqual(2);
    expect(copyButtons.length).toBeGreaterThanOrEqual(2);
    for (const btn of [...revealButtons, ...copyButtons]) {
      expect(btn.disabled).toBe(true);
    }

    // No background polling interval fires reload
    await act(async () => {
      vi.advanceTimersByTime(60_000);
    });
    expect(reload).not.toHaveBeenCalled();

    // Collapsible toggle works and meets 44px touch target class (`min-h-11`)
    const toggle = container.querySelector<HTMLButtonElement>('[data-testid="settings-providers-summary-toggle"]');
    expect(toggle?.className).toContain("min-h-11");
    expect(toggle?.getAttribute("aria-expanded")).toBe("true");
    await act(async () => {
      toggle!.click();
    });
    expect(toggle?.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector('[data-testid="settings-provider-status-kit"]')).toBeNull();

    await act(async () => root.unmount());
  });

  it("supports English localization via tr(ko, en)", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    await act(async () => {
      root.render(
        <SettingsProvidersPanel
          accounts={{
            providers: SAMPLE_PROVIDERS,
            loading: false,
            error: null,
            pendingLogin: null,
            startingProviderId: null,
            removingAccountKey: null,
            reload: () => undefined,
            addAccount: async () => undefined,
            completeLogin: async () => undefined,
            removeAccount: async () => undefined,
            setPrimary: async () => undefined,
          }}
          warningPct={75}
          dangerPct={90}
          tr={en}
        />,
      );
    });

    expect(container.textContent).toContain("Provider availability & auth readiness");
    expect(container.textContent).toContain("Auth slot readiness (read-only)");

    await act(async () => root.unmount());
  });
});
