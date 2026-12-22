// @vitest-environment happy-dom
import { act, useEffect, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { BrowserRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { deleteCampaign, type Campaign } from "../src/api/campaigns";
import { ApiRequestError, request } from "../src/api/httpClient";
import CampaignsPanel from "../src/components/campaigns/CampaignsPanel";
import { legacyTask } from "../src/components/campaigns/campaignOverviewModel";
import CampaignPipeline from "../src/components/campaigns/CampaignPipeline";
import CampaignRelations from "../src/components/campaigns/CampaignRelations";
import { makeCampaignNode } from "../src/components/campaigns/campaignTestFixtures";
import ProjectBoard from "../src/components/projects/ProjectBoard";
import RelationsInspector from "../src/components/campaigns/RelationsInspector";
import {
  EDITOR_HISTORY_KEY,
  isOrphanedEditorEntry,
  resetOrphanedEditorEntries,
  useEditorHistory,
} from "../src/components/campaigns/useEditorHistory";
import type { Agent } from "../src/types";

const mockAgent = { id: "agent-1", name: "Builder", name_ko: "빌더" } as Agent;

vi.mock("../src/contexts/WorkspaceContext", () => ({
  useWorkspace: () => ({ agents: [mockAgent] }),
  useWorkspaceAgents: () => [mockAgent],
}));

vi.mock("../src/api/httpClient", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/api/httpClient")>()),
  request: vi.fn(),
}));

vi.mock("@xyflow/react", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@xyflow/react")>()),
  ReactFlow: ({
    nodes,
    onInit,
    onNodesChange,
    onNodeDoubleClick,
    children,
  }: {
    nodes: Array<{ id: string }>;
    onInit?: (instance: unknown) => void;
    onNodesChange?: (changes: unknown[]) => void;
    onNodeDoubleClick?: (event: unknown, node: { id: string }) => void;
    children?: ReactNode;
  }) => {
    useEffect(() => {
      onInit?.({ fitView: vi.fn(), setViewport: vi.fn(), zoomIn: vi.fn(), zoomOut: vi.fn() });
    }, []); // eslint-disable-line react-hooks/exhaustive-deps
    return (
      <div data-testid="mock-reactflow" data-node-count={nodes.length}>
        {nodes.map((node) => (
          <button
            key={node.id}
            type="button"
            data-rf-node={node.id}
            onClick={() => onNodesChange?.([{ type: "select", id: node.id, selected: true }])}
            onDoubleClick={() => onNodeDoubleClick?.({}, node)}
          />
        ))}
        {children}
      </div>
    );
  },
  Background: () => null,
  MiniMap: () => null,
  Handle: () => null,
}));

const koTr = (ko: string, _en: string) => ko;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  resetOrphanedEditorEntries();
  window.history.replaceState(null, "", "/projects");
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

async function setInputValue(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

describe("Ledger landing approval details", () => {
  it("identifies open LAND_READY ledger tasks without false-positives on completed, blocked, failed, or summary-only text", async () => {
    const openReady = makeCampaignNode("n1", { status: "running", stage: "LAND_READY · 착지 승인 대기", evidence: ["vitest clean"] });
    const bareReady = makeCampaignNode("n-bare", { status: "running", stage: "LAND_READY · 배치 착지 대기" });
    const historicalReady = makeCampaignNode("n-hist", { status: "running", stage: "LAND_READY d5040b28cc → 착지 묶음 1121f → 배포 뒤 확인" });
    const closedOld = makeCampaignNode("n2", { status: "completed", stage: "사용자 승인으로 착지 승인 대기 종료" });
    const blockedNode = makeCampaignNode("n3", { status: "blocked", stage: "LAND_READY", blocker: "CI 실패 확인 필요" });
    const failedNode = makeCampaignNode("n4", { status: "failed", stage: "LAND_READY" });
    const summaryOnly = makeCampaignNode("n5", { status: "running", stage: "구현 중", summary: "완료 후 LAND_READY 예정" });
    expect(legacyTask(openReady).gate?.gate).toBe("landing");
    expect(legacyTask(bareReady).gate).toBeNull();
    expect(legacyTask(historicalReady).gate).toBeNull();
    expect(legacyTask(closedOld).gate).toBeNull();
    expect(legacyTask(blockedNode).gate).toBeNull();
    expect(legacyTask(blockedNode).attention).toBe(true);
    expect(legacyTask(failedNode).gate).toBeNull();
    expect(legacyTask(failedNode).attention).toBe(true);
    expect(legacyTask(summaryOnly).gate).toBeNull();
  });
});

describe("Large projects", () => {
  it("folds finished stages on the board and narrows 430+ cards by search", async () => {
    const nodes = [
      ...Array.from({ length: 399 }, (_, i) => makeCampaignNode(`done-${i}`, { title: `완료 작업 ${i}`, status: "completed", group: "출력·tui_o" })),
      ...Array.from({ length: 35 }, (_, i) => makeCampaignNode(`skip-${i}`, { title: `건너뜀 ${i}`, status: "skipped", group: "dashboard" })),
      makeCampaignNode("run-1", { title: "#8370 크레이트 묶음", status: "running", phase: "implement", group: "statechart", issue_url: "https://github.com/itismyfield/AgentDesk/issues/8370" }),
      makeCampaignNode("pend-1", { title: "#8371 후속 정리", status: "pending", group: "user-blocking" }),
    ];
    await act(async () => {
      root.render(<ProjectBoard tasks={nodes.map((n) => legacyTask(n))} selectedId={null} onOpen={vi.fn()} language="ko" tr={koTr} />);
    });
    const cards = () => [...container.querySelectorAll<HTMLElement>("[data-task-id]")].map((el) => el.dataset.taskId);
    expect(cards()).toEqual(["pend-1", "run-1"]);

    const search = container.querySelector<HTMLInputElement>('input[aria-label="작업 찾기"]')!;
    await setInputValue(search, "#8370");
    expect(cards()).toEqual(["run-1"]);
    await setInputValue(search, "완료 작업 398");
    expect(cards()).toEqual(["done-398"]);
  });

  it("sizes relation dependency chips for 44px touch", async () => {
    const nodeA = makeCampaignNode("a", { title: "출력·tui_o" });
    const nodeB = makeCampaignNode("b", { title: "user-blocking", dependencies: ["a"] });
    await act(async () => {
      root.render(
        <RelationsInspector
          node={nodeB}
          edge={null}
          lock={null}
          busy={false}
          nodes={new Map([["a", nodeA], ["b", nodeB]])}
          cycles={[]}
          errors={new Set()}
          problems={[]}
          overview={{ name: "그룹", meta: "2", changes: [], ties: 0 }}
          cycleText={() => ""}
          act={{ field: vi.fn(), add: vi.fn(), remove: vi.fn(), unlink: vi.fn(), focus: vi.fn() }}
          tr={koTr}
        />,
      );
    });
    const removeDepBtn = container.querySelector<HTMLButtonElement>('button[aria-label*="빼기"]')!;
    expect(removeDepBtn.className).toContain("max-[899px]:!size-11");
  });

  it("renders ledger pipeline stages and CampaignGroupOverview/CampaignGroupTasks on phone (<900px) with SegmentedControl list toggles", async () => {
    const mqSpy = vi.spyOn(window, "matchMedia").mockImplementation(
      (query: string) =>
        ({
          matches: query.includes("max-width: 899px") || query.includes("max-width"),
          media: query,
          onchange: null,
          addListener: vi.fn(),
          removeListener: vi.fn(),
          addEventListener: vi.fn(),
          removeEventListener: vi.fn(),
          dispatchEvent: vi.fn(),
        }) as unknown as MediaQueryList,
    );

    try {
      const mobileCampaign: Campaign = {
        id: "mobile-dag",
        title: "모바일 캠페인",
        description: "",
        status: "active",
        round: 1,
        revision: 1,
        auto_queue: false,
        created_at: "2026-11-25T00:00:00Z",
        updated_at: "2026-11-25T00:00:00Z",
        nodes: [
          makeCampaignNode("g1", { title: "게이트웨이 설계", group: "Gateway", status: "completed", stage: "done" }),
          makeCampaignNode("g2", { title: "게이트웨이 구현", group: "Gateway", status: "running", stage: "구현 중" }),
          makeCampaignNode("r1", { title: "릴레이 연동", group: "Relay", status: "pending", dependencies: ["g1"] }),
        ],
      };

      await act(async () => {
        root.render(<CampaignPipeline campaign={mobileCampaign} tr={koTr} />);
      });
      await act(async () => { await Promise.resolve(); });

      const machine = container.querySelector(".aui-agent-state-machine")!;
      expect(machine).not.toBeNull();
      expect(machine.textContent).toContain("전환");
      expect(machine.textContent).toContain("도달 전");

      // (b) CampaignRelations on phone: Wave GanttTimeline by default -> switch to 그래프 -> interactive CampaignGroupOverview -> drill into CampaignGroupTasks -> switch to 목록 GroupList
      await act(async () => {
        root.render(<CampaignRelations campaign={mobileCampaign} selectedId={null} onOpen={vi.fn()} tr={koTr} />);
      });
      expect(container.querySelector('.aui-gantt-timeline-root[data-axis="wave"]')).not.toBeNull();

      const graphModeBtn = [...container.querySelectorAll('[aria-label="관계도 보기 방식"] button')].find((b) => b.textContent?.trim() === "그래프")!;
      await act(async () => (graphModeBtn as HTMLButtonElement).click());
      expect(container.querySelector('[data-testid="mock-reactflow"]')?.getAttribute("data-node-count")).toBe("2");
      expect(container.querySelector('[aria-label="그룹 목록"]')).toBeNull();

      const gatewayNode = container.querySelector<HTMLButtonElement>('[data-rf-node="campaign-group:Gateway"]')!;
      await act(async () => gatewayNode.click());
      const openGroupBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "그룹 열기")!;
      await act(async () => openGroupBtn.click());

      expect(container.querySelector('[aria-label="이동 줄"]')?.textContent).toContain("전체 그룹");
      expect(container.querySelector('[aria-label="이동 줄"]')?.textContent).toContain("Gateway");
      expect(container.querySelector('[data-testid="mock-reactflow"]')?.getAttribute("data-node-count")).toBe("3");

      const allGroupsBtn = [...container.querySelectorAll('[aria-label="이동 줄"] button')].find((b) => b.textContent?.trim() === "전체 그룹")!;
      await act(async () => (allGroupsBtn as HTMLButtonElement).click());

      const listLayoutBtn = [...container.querySelectorAll('[aria-label="모바일 그래프 표시"] button')].find((b) => b.textContent?.trim() === "목록")!;
      await act(async () => (listLayoutBtn as HTMLButtonElement).click());
      expect(container.querySelector('[data-testid="mock-reactflow"]')).toBeNull();
      const groupList = container.querySelector('[aria-label="그룹 목록"]')!;
      expect(groupList).not.toBeNull();
      expect(groupList.textContent).toContain("선행 그룹 0 · 다음 그룹 1");
      expect(groupList.textContent).toContain("선행 그룹 1 · 다음 그룹 0");
    } finally {
      mqSpy.mockRestore();
    }
  });
});

describe("Shared editor history & saving-leave guard (#8369 P2-a, P2-c, P2-4)", () => {
  it("absorbs orphaned editor history entries when returning via browser Back so Back never spins (P2-4)", async () => {
    const backSpy = vi.spyOn(window.history, "back").mockImplementation(() => undefined);

    function Harness({ open }: { open: boolean }) {
      useEditorHistory({ active: open, enabled: true, onBack: vi.fn() });
      return <div>{open ? "editing" : "closed"}</div>;
    }

    await act(async () => root.render(<Harness open={false} />));
    await act(async () => root.render(<Harness open={true} />));
    expect(window.history.state?.[EDITOR_HISTORY_KEY]).toMatch(/^ed-/);

    // Unmount while open (simulating Alt+1 / rail navigation to another route)
    await act(async () => root.unmount());
    expect(isOrphanedEditorEntry()).toBe(true);

    // Remount in closed state (simulating browser Back returning to /projects)
    root = createRoot(container);
    await act(async () => root.render(<Harness open={false} />));
    expect(backSpy).toHaveBeenCalledOnce();
    expect(window.history.state?.[EDITOR_HISTORY_KEY]).toBeUndefined();
    expect(isOrphanedEditorEntry()).toBe(false);
    backSpy.mockRestore();
  });

  it("wires #8340 ledger campaign deletion: disables active delete, handles 409 conflict, and removes deleted campaigns", async () => {
    const activeLedger: Campaign = {
      id: "active-1",
      title: "진행 중인 원장 캠페인",
      description: "",
      status: "active",
      round: 1,
      revision: 2,
      auto_queue: false,
      created_at: "2026-11-20T00:00:00Z",
      updated_at: "2026-11-26T00:00:00Z",
      nodes: [makeCampaignNode("n1", { status: "running" })],
    };
    const completedLedger: Campaign = {
      id: "done-1",
      title: "완료된 옛 캠페인",
      description: "",
      status: "completed",
      round: 1,
      revision: 4,
      auto_queue: false,
      created_at: "2026-10-01T00:00:00Z",
      updated_at: "2026-10-10T00:00:00Z",
      nodes: [makeCampaignNode("n2", { status: "completed" })],
    };

    vi.mocked(request).mockImplementation(async (url: string, init?: RequestInit) => {
      if (url.startsWith("/api/campaigns?limit=")) {
        return { campaigns: [activeLedger, completedLedger], live: {}, limit: 100, offset: 0 };
      }
      if (url === "/api/campaigns/active-1") {
        return { campaign: activeLedger, live: {} };
      }
      if (url === "/api/campaigns/done-1" && (!init?.method || init.method === "GET")) {
        return { campaign: completedLedger, live: {} };
      }
      return { runs: [] };
    });

    window.history.replaceState(null, "", "/projects?mode=legacy&campaign=active-1");
    await act(async () => {
      root.render(<BrowserRouter><CampaignsPanel language="ko" /></BrowserRouter>);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    // Active campaign has disabled delete button
    const activeDeleteBtn = container.querySelector<HTMLButtonElement>("[data-testid='campaign-delete-trigger']")!;
    expect(activeDeleteBtn).not.toBeNull();
    expect(activeDeleteBtn.disabled).toBe(true);

    await act(async () => {
      window.history.pushState({ key: "list" }, "", "/projects");
      window.dispatchEvent(new PopStateEvent("popstate", { state: window.history.state }));
    });
    await act(async () => container.querySelector<HTMLAnchorElement>('[data-campaign-key="legacy:done-1"]')!.click());

    const enabledDeleteBtn = container.querySelector<HTMLButtonElement>("[data-testid='campaign-delete-trigger']")!;
    expect(enabledDeleteBtn.disabled).toBe(false);
    await act(async () => enabledDeleteBtn.click());

    expect(document.querySelector("[data-testid='campaign-delete-modal']")?.textContent).toContain("완료된 옛 캠페인");

    // Simulate 409 Conflict first
    vi.mocked(request).mockImplementationOnce(async () => {
      throw new ApiRequestError("active campaign cannot be deleted", { status: 409 });
    });
    const confirmBtn = document.querySelector<HTMLButtonElement>("[data-testid='campaign-delete-confirm']")!;
    await act(async () => confirmBtn.click());
    expect(document.querySelector("[data-testid='campaign-delete-error']")?.textContent).toContain("진행 중인 프로젝트는 삭제할 수 없어요");

    // Simulate 200 OK delete
    vi.mocked(request).mockImplementationOnce(async (url, init) => {
      expect(url).toBe("/api/campaigns/done-1");
      expect(init?.method).toBe("DELETE");
      return { deleted: "done-1", deleted_revisions: 4 };
    });
    await act(async () => confirmBtn.click());

    expect(document.querySelector("[data-testid='campaign-delete-modal']")).toBeNull();
    expect(container.querySelector('[data-campaign-key="legacy:active-1"]')).not.toBeNull();
    expect(container.querySelector('[data-campaign-key="legacy:done-1"]')).toBeNull();

    // Direct API helper check
    vi.mocked(request).mockResolvedValueOnce({ deleted: "slug/a", deleted_revisions: 1 });
    const res = await deleteCampaign("slug/a");
    expect(res).toEqual({ deleted: "slug/a", deleted_revisions: 1 });
    expect(vi.mocked(request)).toHaveBeenLastCalledWith(
      "/api/campaigns/slug%2Fa",
      { method: "DELETE", suppressErrorToast: true },
      expect.anything(),
    );
  });
});
