// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, useLocation } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ToastProvider } from "../components/common/overlay/ToastProvider";
import { SettingsProvider } from "../contexts/SettingsContext";
import { WorkspaceProvider } from "../contexts/WorkspaceContext";
import { DEFAULT_SETTINGS, type CompanySettings } from "../types";
import AppShell from "./AppShell";
import { useShellFocus } from "./shellFocus";

vi.mock("./AppShellRoutes", () => ({
  default: function MockAppShellRoutes() {
    const location = useLocation();
    useShellFocus(location.pathname === "/focused-editor", "window");
    return <div data-testid="mock-route-body">Route content</div>;
  },
}));

const FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  '[tabindex]:not([tabindex="-1"])',
].join(", ");

const storageEntries = new Map<string, string>();
const memoryStorage: Storage = {
  get length() {
    return storageEntries.size;
  },
  clear() {
    storageEntries.clear();
  },
  getItem(key: string) {
    return storageEntries.get(key) ?? null;
  },
  key(index: number) {
    return Array.from(storageEntries.keys())[index] ?? null;
  },
  removeItem(key: string) {
    storageEntries.delete(key);
  },
  setItem(key: string, value: string) {
    storageEntries.set(key, String(value));
  },
};

describe("AppShell skip-to-content link", () => {
  let container: HTMLDivElement;
  let root: Root;
  let consoleErrorSpy: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal(
      "fetch",
      vi.fn(async () =>
        new Response(JSON.stringify({ error: "offline" }), {
          status: 503,
          headers: { "Content-Type": "application/json" },
        }),
      ),
    );
    Object.defineProperty(window, "localStorage", {
      configurable: true,
      writable: true,
      value: memoryStorage,
    });
    memoryStorage.clear();

    const dialog = HTMLDialogElement.prototype as HTMLDialogElement & {
      showModal?: () => void;
      show?: () => void;
      close?: () => void;
    };
    if (typeof dialog.showModal !== "function") {
      dialog.showModal = function showModal(this: HTMLDialogElement) {
        this.setAttribute("open", "");
      };
    }
    if (typeof dialog.show !== "function") {
      dialog.show = function show(this: HTMLDialogElement) {
        this.setAttribute("open", "");
      };
    }
    if (typeof dialog.close !== "function") {
      dialog.close = function close(this: HTMLDialogElement) {
        this.removeAttribute("open");
      };
    }

    consoleErrorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    memoryStorage.clear();
    consoleErrorSpy.mockRestore();
    vi.unstubAllGlobals();
  });

  async function renderShell(options?: {
    language?: CompanySettings["language"];
    initialPath?: string;
    agentsFailed?: boolean;
  }) {
    const settings: CompanySettings = {
      ...DEFAULT_SETTINGS,
      language: options?.language ?? "ko",
    };
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    await act(async () => {
      root.render(
        <QueryClientProvider client={client}>
          <MemoryRouter initialEntries={[options?.initialPath ?? "/home"]}>
            <ToastProvider>
              <WorkspaceProvider
                initialAgents={options?.agentsFailed ? null : []}
                initialSessions={[]}
                pushNotification={() => ""}
              >
                <SettingsProvider initialSettings={settings}>
                  <AppShell
                    wsConnected={true}
                    notifications={[]}
                    pushNotification={() => ""}
                    dismissNotification={() => {}}
                  />
                </SettingsProvider>
              </WorkspaceProvider>
            </ToastProvider>
          </MemoryRouter>
        </QueryClientProvider>,
      );
    });
  }

  it("shows an agent read failure instead of an empty running list and clears it after recovery", async () => {
    const originalMatchMedia = window.matchMedia;
    const languages = [
      ["ko", "에이전트 목록을 불러오지 못했어요", "조회 실패"],
      ["en", "Could not load agents", "Load failed"],
      ["ja", "エージェント一覧を読み込めませんでした", "取得失敗"],
      ["zh", "无法加载代理列表", "加载失败"],
    ] as const;
    try {
      for (const [language, failure, compact] of languages) {
        for (const mobile of [false, true]) {
          window.matchMedia = vi.fn().mockImplementation((query: string) => ({
            matches: mobile && ["(max-width: 899px)", "(max-width: 419px)", "(max-width: 359px)"].includes(query),
            media: query,
            addListener: vi.fn(), removeListener: vi.fn(),
            addEventListener: vi.fn(), removeEventListener: vi.fn(), dispatchEvent: vi.fn(),
          }));
          vi.mocked(fetch).mockImplementation(async () => new Response('{"error":"offline"}', { status: 503 }));
          await renderShell({ language, agentsFailed: true });
          const trigger = container.querySelector<HTMLButtonElement>(".aui-running-now-trigger")!;
          const empty = () => container.querySelector(".aui-running-now-empty")?.textContent;
          expect(trigger.querySelector(".aui-running-now-word")?.textContent).toBe(mobile ? compact : failure);
          await act(async () => trigger.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 })));
          expect(container.querySelector(".aui-running-now-panel")?.hasAttribute("open")).toBe(true);
          expect(empty()).toBe(failure);

          vi.mocked(fetch).mockImplementation(async (input) => String(input).endsWith("/api/agents")
            ? new Response('{"agents":[]}', { status: 200, headers: { "Content-Type": "application/json" } })
            : new Response('{"error":"offline"}', { status: 503 }));
          await act(async () => window.dispatchEvent(new CustomEvent("pcd-ws-event", { detail: { type: "agent_created" } })));
          expect(trigger.querySelector(".aui-running-now-word")?.textContent).toBe(mobile ? "0" : language === "ko" ? "실행 없음" : "0 running");
          expect(empty()).toBe(language === "ko" ? "지금 일하는 에이전트가 없어요." : "No agents or lanes are running right now.");
          await act(async () => root.unmount());
          root = createRoot(container);
        }
      }
    } finally {
      window.matchMedia = originalMatchMedia;
    }
  });

  it("renders as the first focusable element inside app-shell-frame in Korean and focuses main on activation", async () => {
    await renderShell({ language: "ko" });

    const frame = container.querySelector<HTMLElement>('[data-testid="app-shell-frame"]')!;
    const focusables = Array.from(frame.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
    expect(focusables.length).toBeGreaterThan(1);

    const firstFocusable = focusables[0] as HTMLAnchorElement;
    expect(firstFocusable.tagName).toBe("A");
    expect(firstFocusable.classList.contains("skip-to-content")).toBe(true);
    expect(firstFocusable.getAttribute("href")).toBe("#main-content");
    expect(firstFocusable.textContent).toBe("본문으로 건너뛰기");

    const main = container.querySelector<HTMLElement>("main#main-content")!;
    expect(main).not.toBeNull();
    expect(main.getAttribute("tabindex")).toBe("-1");

    const clickEvent = new MouseEvent("click", { bubbles: true, cancelable: true });
    await act(async () => {
      firstFocusable.dispatchEvent(clickEvent);
    });

    expect(clickEvent.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(main);
  });

  it("becomes inert when a modal overlay is open", async () => {
    await renderShell({ language: "ko" });

    const frame = container.querySelector<HTMLElement>('[data-testid="app-shell-frame"]')!;
    const skipLink = frame.querySelector<HTMLAnchorElement>("a.skip-to-content")!;
    expect(frame.hasAttribute("inert")).toBe(false);
    expect(frame.contains(skipLink)).toBe(true);

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "?", bubbles: true }));
    });

    expect(frame.hasAttribute("inert")).toBe(true);
  });

  it("omits the skip link when full-window focused mode hides the sidebar and top bar", async () => {
    await renderShell({ language: "ko", initialPath: "/focused-editor" });

    expect(container.querySelector("a.skip-to-content")).toBeNull();
    expect(container.querySelector('[data-testid="topbar"]')).toBeNull();
    expect(container.querySelector("main#main-content")).not.toBeNull();
  });
});
