// @vitest-environment happy-dom

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, useLocation } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { OverlayProvider } from "../components/common/overlay";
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
            <OverlayProvider>
              <WorkspaceProvider
                initialAgents={[]}
                initialSessions={[]}
                pushNotification={() => ""}
              >
                <SettingsProvider initialSettings={settings} initialStats={null}>
                  <AppShell
                    wsConnected={true}
                    wsLastEventTs={null}
                    notifications={[]}
                    pushNotification={() => ""}
                    updateNotification={() => {}}
                    dismissNotification={() => {}}
                  />
                </SettingsProvider>
              </WorkspaceProvider>
            </OverlayProvider>
          </MemoryRouter>
        </QueryClientProvider>,
      );
    });
  }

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

  it("localizes the skip link text in English when language is en", async () => {
    await renderShell({ language: "en" });

    const skipLink = container.querySelector<HTMLAnchorElement>("a.skip-to-content")!;
    expect(skipLink).not.toBeNull();
    expect(skipLink.textContent).toBe("Skip to main content");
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
