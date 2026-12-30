// @vitest-environment happy-dom

import { act, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Circle } from "lucide-react";
import AgentRow from "../components/agent-manager/AgentRow";
import type { HomeAgent } from "../components/home/homeModel";
import { RunningNow } from "../kit/pro/running-now";
import type { Agent } from "../types";
import { AppMobileNavigation } from "./AppMobileNavigation";
import { AppTopBar } from "./AppTopBar";
import { APP_ROUTES, findRouteByPath } from "./routes";
import { MOBILE_PRIMARY_ROUTE_IDS } from "./shellNavigationConfig";

const primaryRoutes = APP_ROUTES.filter(route => MOBILE_PRIMARY_ROUTE_IDS.includes(route.id));
const moreRoutes = APP_ROUTES.filter(route => !MOBILE_PRIMARY_ROUTE_IDS.includes(route.id));

function accessibleTextContent(root: Element): string {
  const parts: string[] = [];
  const walk = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      parts.push(node.textContent ?? "");
      return;
    }
    if (node.nodeType === Node.ELEMENT_NODE) {
      const el = node as Element;
      if (el.getAttribute("aria-hidden") === "true") return;
      for (const child of el.childNodes) walk(child);
    }
  };
  walk(root);
  return parts.join("").replace(/\s+/g, " ").trim();
}

describe("WCAG 2.2 SC 2.5.3 Label in Name alignment", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    vi.unstubAllGlobals();
  });

  it("AppTopBar search button exposes exact visible label without aria-label override and hides Kbd from AT", async () => {
    const agentsRoute = findRouteByPath("/agents");
    for (const { isKo, expected } of [
      { isKo: false, expected: "Search" },
      { isKo: true, expected: "찾기" },
    ]) {
      await act(async () => {
        root.render(
          <MemoryRouter initialEntries={["/agents"]}>
            <AppTopBar
              currentRoute={agentsRoute}
              wsConnected={true}
              dismissNotification={() => {}}
              isKo={isKo}
              isMobileViewport={false}
              headerZIndex={20}
              notificationBadgeCount={0}
              popoverZIndex={40}
              recentNotifications={[]}
              resolvedTheme="dark"
              runningTasks={[]}
              setShowCommandPalette={() => {}}
              setShowNotificationPanel={() => {}}
              setShowTweaksPanel={() => {}}
              showNotificationPanel={false}
              toggleShellTheme={() => {}}
            />
          </MemoryRouter>,
        );
      });

      const searchBtn = container.querySelector<HTMLButtonElement>('button[data-testid="topbar-search"]')!;
      expect(searchBtn.hasAttribute("aria-label")).toBe(false);
      expect(searchBtn.getAttribute("aria-keyshortcuts")).toBe("Meta+K Control+K");
      const kbd = searchBtn.querySelector("kbd");
      expect(kbd?.getAttribute("aria-hidden")).toBe("true");
      expect(accessibleTextContent(searchBtn)).toBe(expected);
    }
  });

  it("RunningNow trigger separates count and status word with whitespace matching aria-label verbatim", async () => {
    await act(async () => {
      root.render(
        <RunningNow
          tasks={[
            { id: "t1", title: "Task 1", step: "Working", status: "running" },
          ]}
          labels={{ title: "Running now", running: "Running" }}
        />,
      );
    });

    const trigger = container.querySelector<HTMLButtonElement>(".aui-running-now-trigger")!;
    const visibleText = accessibleTextContent(trigger);
    expect(visibleText).toBe("1 Running");
    expect(trigger.getAttribute("aria-label")).toContain(visibleText);

    await act(async () => {
      root.render(
        <RunningNow
          tasks={[
            { id: "t1", title: "Task 1", step: "Working", status: "running" },
            { id: "t2", title: "Task 2", step: "Needs reply", status: "waiting" },
          ]}
          labels={{ title: "Running now", running: "Running", waitingOne: "Waiting", waitingMany: "Waiting" }}
        />,
      );
    });

    const bothVisible = accessibleTextContent(trigger);
    expect(bothVisible).toBe("1 Running 1 Waiting");
    expect(trigger.getAttribute("aria-label")).toBe("Running now: 1 Running, 1 Waiting");

    await act(async () => {
      root.render(
        <RunningNow
          tasks={[
            { id: "t3", title: "Task 3", step: "Paused", status: "paused" },
          ]}
          labels={{ title: "백그라운드 작업", paused: "일시정지" }}
        />,
      );
    });

    const pausedVisible = accessibleTextContent(trigger);
    expect(pausedVisible).toBe("1 일시정지");
    expect(trigger.getAttribute("aria-label")).toContain(pausedVisible);

    await act(async () => { trigger.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 0 })); });
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
  });

  it("AgentRow derives accessible name from visible content and shows a visible warning when warn is true", async () => {
    const agent: Agent = {
      id: "agent-ada",
      name: "Ada Dashboard",
      name_ko: "아다",
      avatar_emoji: "🤖",
      personality: null,
      status: "working",
      cli_provider: "codex",
      stats_tasks_done: 12,
      stats_tokens: 0,
      created_at: 0,
    };
    const entry: HomeAgent = {
      agent,
      state: "working",
      seenAt: null,
    };

    const trEn = (_ko: string, en: string) => en;
    const trKo = (ko: string, _en: string) => ko;

    await act(async () => {
      root.render(
        <AgentRow
          entry={entry}
          line="Working on task"
          warn={true}
          locale="en"
          tr={trEn}
          selected={true}
          onSelect={() => {}}
        />,
      );
    });

    const rowBtn = container.querySelector<HTMLButtonElement>('[data-testid="agents-row-agent-ada"]')!;
    expect(rowBtn.hasAttribute("aria-label")).toBe(false);
    expect(rowBtn.getAttribute("aria-current")).toBe("true");
    const textEn = accessibleTextContent(rowBtn);
    expect(textEn).toContain("Ada Dashboard");
    expect(textEn).toContain("Codex");
    expect(textEn).toContain("12 done");
    expect(textEn).toContain("Settings to check");

    await act(async () => {
      root.render(
        <AgentRow
          entry={entry}
          line="작업 중"
          warn={false}
          locale="ko"
          tr={trKo}
          selected={false}
          onSelect={() => {}}
        />,
      );
    });

    expect(rowBtn.hasAttribute("aria-label")).toBe(false);
    expect(accessibleTextContent(rowBtn)).toContain("완료 12");
    expect(rowBtn.textContent).not.toContain("설정 확인 필요");
  });

  it("AppMobileNavigation More sheet RowButtons omit overriding aria-label and expose label and description", async () => {
    const moreMenuRef = createRef<HTMLDivElement>();
    const currentMore = moreRoutes[0];

    await act(async () => {
      root.render(
        <MemoryRouter><AppMobileNavigation
          activeRouteId="more"
          bottomSheetZIndex={50}
          currentRouteId={currentMore.id}
          iconForRoute={() => Circle}
          isKo={false}
          moreMenuRef={moreMenuRef}
          moreOpen={true}
          moreRoutes={moreRoutes}
          navigateToRoute={() => {}}
          primaryRoutes={primaryRoutes}
          resolvedTheme="dark"
          setMoreOpen={() => {}}
          setShowTweaksPanel={() => {}}
          toggleShellTheme={() => {}}
          tabbarHeight="60px"
          tabbarZIndex={30}
        /></MemoryRouter>,
      );
    });

    expect(container.querySelector('[data-testid="app-mobile-tab-projects"]')?.textContent).toContain("Projects");
    for (const route of moreRoutes) {
      const btn = container.querySelector<HTMLButtonElement>(`[data-testid="app-mobile-more-${route.id}"]`)!;
      expect(btn.hasAttribute("aria-label")).toBe(false);
      const text = accessibleTextContent(btn);
      expect(text).toContain(route.labelEn);
      expect(text).toContain(route.descriptionEn);
      if (route.id === currentMore.id) {
        expect(btn.getAttribute("aria-current")).toBe("page");
      } else {
        expect(btn.getAttribute("aria-current")).toBeNull();
      }
    }
  });
});
