// @vitest-environment happy-dom

import { act, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ProviderAuthProvider } from "./SettingsProvidersModel";
import { SettingsProvidersPanel } from "./SettingsProvidersPanel";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const ko = (k: string, _e: string) => k;
const en = (_k: string, e: string) => e;

const usage = (name: string, utilization: number | null) => ({
  buckets: [{ name, limit: 100, used: null, remaining: null, reset: null, utilization }],
  stale: false, unsupported: false, reason: null,
});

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
        bound_channels: [],
        usage: usage("5h", 35),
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
        bound_agents: [],
        bound_channels: [],
        usage: usage("5h", 20),
      },
      {
        id: "work",
        home: "~/.adk/profiles/codex/work",
        bound_agents: ["reviewer"],
        bound_channels: [],
        usage: usage("5h", 82),
      },
    ],
  },
];

async function mount(tr: typeof ko, extra: Partial<ComponentProps<typeof SettingsProvidersPanel>["accounts"]> = {}) {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  const accounts = {
    providers: SAMPLE_PROVIDERS,
    loading: false,
    error: null,
    pendingLogin: null,
    startingProviderId: null,
    removingAccountKey: null,
    reload: vi.fn(),
    addAccount: vi.fn(async () => undefined),
    completeLogin: vi.fn(async () => undefined),
    removeAccount: vi.fn(async () => undefined),
    setPrimary: vi.fn(async () => undefined),
    ...extra,
  };
  await act(async () => {
    root.render(<SettingsProvidersPanel accounts={accounts} warningPct={75} dangerPct={90} tr={tr} />);
  });
  const row = (id: string) => container.querySelector<HTMLElement>(`[data-testid="settings-provider-${id}"]`)!;
  const button = (scope: ParentNode, text: string) => [...scope.querySelectorAll("button")].find((item) => item.textContent?.trim() === text);
  return { container, accounts, row, button, unmount: () => act(async () => root.unmount()) };
}

describe("SettingsProvidersPanel", () => {
  beforeEach(() => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => url === "/api/provider-cli"
      ? Response.json({ catalog: [] })
      : Response.json({ status: "not_installed" }, { status: 503 }));
  });
  afterEach(() => {
    vi.restoreAllMocks();
    document.body.innerHTML = "";
    vi.useRealTimers();
  });

  it("lists all cswap slots without identities, switches by number and separates assigned sign-ins", async () => {
    let active = 2;
    const email = "private@example.invalid";
    vi.mocked(fetch).mockImplementation(async (url, init) => {
      if (url === "/api/claude-accounts/switch" && init?.method === "POST") {
        active = Number(JSON.parse(String(init.body)).account);
        return Response.json({ status: "ok", switched: true });
      }
      return Response.json({ accounts: [1, 2, 3, 4, 5].map((number) => ({ number, active: number === active, label: email, email })) });
    });
    const claude = SAMPLE_PROVIDERS[0];
    const extra = { ...claude.accounts[0], id: "work", home: "~/.adk/profiles/claude/work" };
    const { row, unmount } = await mount(ko, { providers: [{ ...claude, accounts: [...claude.accounts, extra] }] });
    const panel = row("claude");
    expect(panel.textContent).toContain("cswap 계정 5개");
    await act(async () => panel.querySelector("button")!.click());
    const list = panel.querySelector('ul[aria-label="cswap"]')!;
    expect(list.children).toHaveLength(5);
    expect(list.textContent).toContain("2번 · 사용 중");
    expect(panel.innerHTML).not.toContain(email);
    expect(list.textContent).not.toContain("work");
    expect(panel.textContent).toContain(extra.home);
    await act(async () => list.querySelector<HTMLButtonElement>('[aria-label="3번 계정으로 전환"]')!.click());
    expect(active).toBe(2);
    await act(async () => list.querySelector<HTMLButtonElement>('[data-testid="stats-claude-switch-submit"]')!.click());
    expect(list.textContent).toContain("3번 · 사용 중");
    await unmount();
  });

  it("shows one line per provider, opens details on demand and never polls", async () => {
    vi.useFakeTimers();
    vi.mocked(fetch).mockImplementation(async (url) => url === "/api/provider-cli"
      ? Response.json({ catalog: [
          { id: "claude", display_name: "Claude", supports_resume: true, supports_attachments: true },
          { id: "codex", display_name: "Codex", supports_resume: true },
          { id: "limited-cli", display_name: "Limited CLI", supports_resume: false, resume_unavailable_reason: "대화 저장 안 함", supports_attachments: false, attachments_unavailable_reason: "글만 가능" },
        ] })
      : Response.json({ status: "not_installed" }, { status: 503 }));
    const { container, accounts, row, button, unmount } = await mount(ko);
    const features = (name: string) => [...container.querySelectorAll("dt")].find((term) => term.textContent === name)?.parentElement?.textContent;
    expect(features("Claude")).toContain("파일 첨부 · 지원");
    expect(features("Codex")).toContain("대화 재개 · 지원");
    expect(features("Codex")).toContain("파일 첨부 · 확인 불가");
    expect(features("Limited CLI")).toContain("대화 재개 · 미지원 · 대화 저장 안 함");
    expect(features("Limited CLI")).toContain("파일 첨부 · 미지원 · 글만 가능");
    expect(row("claude").textContent).toContain("35% 사용");
    expect(row("codex").textContent).toContain("82% 사용");
    expect(container.querySelector('[data-testid^="settings-provider-account-"]')).toBeNull();
    expect(container.textContent).not.toMatch(/sk-|••••/);
    expect(container.querySelector("input")).toBeNull();

    const toggle = row("codex").querySelector("button")!;
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    await act(async () => toggle.click());
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(row("codex").textContent).toContain("주의 기준 75%");
    const [first, second] = [...row("codex").querySelectorAll<HTMLElement>('[data-testid^="settings-provider-account-"]')];
    expect(first.textContent).toContain("기본 로그인");
    expect(second.textContent).toContain("~/.adk/profiles/codex/work");
    expect(second.textContent).toContain("reviewer");
    expect(second.querySelector('[data-testid="settings-provider-usage-bar"]')?.getAttribute("data-level")).toBe("warning");

    await act(async () => button(first, "먼저 쓰기")!.click());
    expect(accounts.setPrimary).toHaveBeenCalledWith("codex", "default");
    expect(button(second, "먼저 쓰기")).toBeUndefined();
    await act(async () => button(row("codex"), "계정 추가")!.click());
    expect(accounts.addAccount).toHaveBeenCalledWith("codex");

    await act(async () => { vi.advanceTimersByTime(60_000); });
    expect(accounts.reload).not.toHaveBeenCalled();
    await act(async () => toggle.click());
    expect(container.querySelector('[data-testid^="settings-provider-account-"]')).toBeNull();
    await act(async () => row("claude").querySelector("button")!.click());
    expect(row("claude").textContent).toContain("기본 로그인");
    expect(row("claude").textContent).not.toContain("cswap");
    await unmount();
  });

  it("asks before unlinking an extra account and never offers it for the default sign-in", async () => {
    const { accounts, row, unmount } = await mount(ko);
    await act(async () => row("codex").querySelector("button")!.click());
    const menus = row("codex").querySelectorAll<HTMLButtonElement>('[aria-haspopup="menu"]');
    expect([...menus].map((menu) => menu.getAttribute("aria-label"))).toEqual(["work 계정 메뉴"]);
    await act(async () => menus[0].click());
    await act(async () => document.querySelector<HTMLElement>('[role="menuitem"]')!.click());
    expect(accounts.removeAccount).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("계정 연결을 해제할까요?");
    const confirm = [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button, [role="alertdialog"] button')].find((item) => item.textContent?.trim() === "연결 해제")!;
    await act(async () => confirm.click());
    expect(accounts.removeAccount).toHaveBeenCalledWith("codex", "work");
    await unmount();
  });

  it("explains a pending sign-in, an error and an empty list, in English too", async () => {
    const pending = await mount(en, { pendingLogin: { providerId: "codex", profileId: "work", session: "s", attach: "tmux attach -t s" } as never });
    const login = pending.container.querySelector('[data-testid="settings-providers-login-pending"]')!;
    expect(login.textContent).toContain("tmux attach -t s");
    await act(async () => login.querySelector<HTMLButtonElement>('[data-testid="settings-providers-login-complete"]')!.click());
    expect(pending.accounts.completeLogin).toHaveBeenCalledTimes(1);
    expect(pending.row("codex").textContent).toContain("82% used");
    await pending.unmount();

    const failed = await mount(en, { providers: [], error: "Could not load accounts" });
    expect(failed.container.querySelector('[role="alert"]')?.textContent).toContain("Could not load accounts");
    expect(failed.container.textContent).not.toContain("No accounts to show");
    await failed.unmount();

    const empty = await mount(en, { providers: [] });
    expect(empty.container.textContent).toContain("No accounts to show");
    await empty.unmount();
  });
});
