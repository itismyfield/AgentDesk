// @vitest-environment happy-dom

import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { payloadContainsSecrets, type ProviderAuthProvider } from "./SettingsProvidersModel";
import {
  SettingsProvidersPanel,
  buildSettingsProviderSlots,
  buildSettingsProviderStatusItems,
} from "./SettingsProvidersPanel";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const ko = (k: string, _e: string) => k;
const en = (_k: string, e: string) => e;

type Account = ProviderAuthProvider["accounts"][number];
const account = (fields: Partial<Account> & Pick<Account, "id" | "home">): Account => ({ bound_agents: [], bound_channels: [], usage: null, ...fields });
const usage = (fields: Partial<NonNullable<Account["usage"]>>): Account["usage"] => ({ buckets: [], stale: false, unsupported: false, reason: null, ...fields });

const SAMPLE_PROVIDERS: ProviderAuthProvider[] = [
  {
    id: "claude",
    default_home: "~/.claude",
    primary_profile_id: "default",
    accounts: [
      account({
        id: "default",
        home: "~/.claude",
        bound_agents: ["builder"],
        usage: usage({ buckets: [{ name: "5h", utilization: 35 }] }),
      }),
    ],
  },
  {
    id: "codex",
    default_home: "~/.codex",
    primary_profile_id: "work",
    accounts: [
      account({
        id: "default",
        home: "~/.codex",
        usage: usage({ buckets: [{ name: "5h", utilization: 20 }] }),
      }),
      account({
        id: "work",
        home: "~/.adk/profiles/codex/work",
        bound_agents: ["reviewer"],
        usage: usage({ buckets: [{ name: "5h", utilization: 82 }] }),
      }),
    ],
  },
];

describe("SettingsProvidersPanel", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  it("derives ProviderStatus and read-only auth slots without holding raw secrets", () => {
    const statusItems = buildSettingsProviderStatusItems(
      SAMPLE_PROVIDERS,
      75,
      90,
      ko,
    );
    expect(statusItems.map((s) => ({ id: s.id, status: s.status, latencyMs: s.latencyMs, days: s.days }))).toEqual([
      { id: "claude", status: "operational", latencyMs: undefined, days: [] },
      { id: "codex", status: "degraded", latencyMs: undefined, days: [] },
    ]);

    const unreadable: ProviderAuthProvider[] = [
      { id: "claude", default_home: "~/.claude", primary_profile_id: "default", accounts: [account({ id: "default", home: "~/.claude", usage: usage({ unsupported: true }) })] },
      { id: "codex", default_home: "~/.codex", primary_profile_id: "default", accounts: [account({ id: "default", home: "~/.codex" })] },
      { id: "codex", default_home: "~/.codex", primary_profile_id: "default", accounts: [account({ id: "default", home: "~/.codex", usage: usage({ buckets: [{ name: "7d", utilization: null }] }) })] },
      { id: "claude", default_home: "~/.claude", primary_profile_id: "default", accounts: [account({ id: "default", home: "~/.claude", usage: usage({ stale: true }) })] },
    ];
    const unreadableItems = buildSettingsProviderStatusItems(unreadable, 75, 90, ko);
    expect(unreadableItems.map((i) => i.status)).toEqual(["unknown", "unknown", "unknown", "degraded"]);
    expect(unreadableItems[0].incident?.title).toBe("Claude 사용량 확인 불가");

    const slots = buildSettingsProviderSlots(SAMPLE_PROVIDERS, ko);
    expect(slots).toEqual([
      { providerId: "claude", connected: true, detail: "프로필 1개 · 기본 슬롯" },
      { providerId: "codex", connected: true, detail: "프로필 2개 · 기본: work" },
    ]);
    expect(buildSettingsProviderSlots([{ ...SAMPLE_PROVIDERS[0], accounts: [] }], en)).toEqual([
      { providerId: "claude", connected: false, detail: "No profiles yet" },
    ]);
    expect(payloadContainsSecrets(slots)).toBe(false);
  });

  it("renders ProviderStatus and a read-only slot list with no key controls and zero auto-polling timers", async () => {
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
    statusKit!.querySelectorAll("style").forEach((el) => el.remove());
    expect(statusKit!.textContent).toContain("주의 1 · 사용 가능 1");
    expect(statusKit!.textContent).not.toMatch(/Refresh in|Operational|Degraded|Outage|uptime|\d ms|%/i);
    expect(statusKit!.querySelector(".aui-provider-status-bar")).toBeNull();

    const slotList = container.querySelector<HTMLElement>('[data-testid="settings-provider-slots"]')!;
    expect(slotList.textContent).toContain("인증 슬롯 연결 현황 (읽기 전용)");
    expect(slotList.textContent).toContain("프로필 2개 · 기본: work");
    expect(slotList.textContent).not.toMatch(/sk-|••••/);
    expect(slotList.querySelectorAll("button, input")).toHaveLength(0);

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
