// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { legacyTask, type OverviewTask } from "./campaignOverviewModel";
import CampaignLoopPetriSection, {
  buildCampaignLoopModel,
  buildCampaignPetriModel,
  type CampaignTaskWithDeps,
} from "./CampaignLoopPetriSection";
import { makeCampaignNode } from "./campaignTestFixtures";
import type { Campaign } from "../../api/campaigns";

const tr = (_ko: string, en: string) => en;

function makeTask(
  id: string,
  overrides: Partial<CampaignTaskWithDeps> = {},
): CampaignTaskWithDeps {
  return {
    id,
    title: `Task ${id}`,
    number: `#${id}`,
    status: "pending",
    marker: { tone: "plan", ratio: 0 },
    stage: "plan",
    step: ["조사·설계", "Plan"],
    summary: null,
    benefit: null,
    blocker: null,
    group: null,
    updatedAt: "2026-11-30T00:00:00Z",
    session: null,
    agent: null,
    prUrl: null,
    attention: false,
    gate: null,
    progress: null,
    sessionNow: null,
    ...overrides,
  };
}

describe("CampaignLoopPetriSection", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    vi.useRealTimers();
    await act(async () => root.unmount());
    container.remove();
  });

  it("renders nothing when tasks array is empty", async () => {
    await act(async () => {
      root.render(<CampaignLoopPetriSection tasks={[]} tr={tr} />);
    });
    expect(container.querySelector('[data-testid="campaign-loop-petri-section"]')).toBeNull();
  });

  it("computes canonical 5-stage loop steps and backward rework arcs from real task states", () => {
    const tasks: OverviewTask[] = [
      makeTask("1", { status: "completed", stage: "done" }),
      makeTask("2", { status: "running", stage: "implement", agent: "coder-1", marker: { tone: "progress", ratio: 0.6 } }),
      makeTask("3", { status: "blocked", stage: "review", blocker: "Missing edge-case test" }),
      makeTask("4", { status: "running", stage: "fix", summary: "Addressing review finding", marker: { tone: "progress", ratio: 0.4 } }),
    ];

    const model = buildCampaignLoopModel(tasks, undefined, tr);
    expect(model.steps.map((s) => s.id)).toEqual(["plan", "build", "review", "repair", "merge"]);
    expect(model.steps.find((s) => s.id === "plan")?.status).toBe("done");
    expect(model.steps.find((s) => s.id === "build")?.status).toBe("running");
    expect(model.steps.find((s) => s.id === "review")?.status).toBe("failed");
    expect(model.steps.find((s) => s.id === "repair")?.status).toBe("running");
    expect(model.steps.find((s) => s.id === "merge")?.status).toBe("done");

    const repairLoop = model.loops.find((l) => l.from === "repair" && l.to === "build");
    const reviewLoop = model.loops.find((l) => l.from === "review" && l.to === "build");
    expect(repairLoop?.count).toBe(1);
    expect(reviewLoop?.count).toBe(1);
    expect(reviewLoop?.reasons?.[0]).toContain("Missing edge-case test");
    expect(model.reworkTotal).toBe(2);
  });

  it("builds PetriNet places (completed predecessors with tokens=1), gated transitions, and clamps >12 tasks", () => {
    const campaignNodes = [
      makeCampaignNode("dep-done", { title: "Schema ready", status: "completed", stage: "done", dependencies: [] }),
      makeCampaignNode("dep-open", { title: "API handler", status: "running", stage: "implement", dependencies: [] }),
      makeCampaignNode("join-gate", {
        title: "Release merge",
        status: "running",
        stage: "착지 승인 대기",
        next_action: "착지 승인 대기",
        dependencies: ["dep-done", "dep-open"],
      }),
    ];
    const campaign: Campaign = {
      id: "camp-1",
      title: "Join campaign",
      description: "",
      status: "active",
      round: 1,
      revision: 1,
      auto_queue: false,
      nodes: campaignNodes,
      created_at: "2026-11-30T00:00:00Z",
      updated_at: "2026-11-30T00:00:00Z",
    };
    const tasks = campaignNodes.map((n) => legacyTask(n));

    const petri = buildCampaignPetriModel(tasks, campaign, tr);
    const donePlace = petri.places.find((p) => p.id === "place:dep-done");
    expect(donePlace?.tokens).toBe(1);

    const joinTrans = petri.transitions.find((t) => t.id === "trans:join-gate");
    expect(joinTrans?.inputs).toEqual(["place:dep-done", "place:dep-open"]);
    expect(joinTrans?.person?.name).toContain("Landing approval gate");

    const manyTasks = Array.from({ length: 16 }, (_, idx) =>
      makeTask(`t-${idx}`, {
        status: idx < 3 ? "completed" : "running",
        stage: "implement",
        dependsOn: idx > 0 ? [`t-${idx - 1}`] : [],
      }),
    );
    const clamped = buildCampaignPetriModel(manyTasks, undefined, tr);
    expect(clamped.clampedCount).toBe(4);
    expect(clamped.transitions.length).toBeLessThanOrEqual(12);
  });

  it("switches between AgentLoop and PetriNet via 44px SegmentedControl with zero background timers", async () => {
    vi.useFakeTimers();
    const tasks: CampaignTaskWithDeps[] = [
      makeTask("a", { title: "Core types", status: "completed", stage: "done" }),
      makeTask("b", {
        title: "Merge gate",
        status: "running",
        stage: "merge",
        dependsOn: ["a"],
        gate: { gate: "merge", openedAt: "2026-11-30T00:00:00Z", evidenceNote: "CI green" },
      }),
    ];

    await act(async () => {
      root.render(<CampaignLoopPetriSection tasks={tasks} tr={tr} />);
    });

    expect(container.querySelector('[data-testid="campaign-agent-loop-view"]')).not.toBeNull();
    await act(async () => { vi.advanceTimersByTime(300); });
    expect(container.querySelector(".aui-agent-loop")).not.toBeNull();
    expect(vi.getTimerCount()).toBe(0);

    const petriTab = Array.from(container.querySelectorAll<HTMLButtonElement>('[role="tab"]')).find(
      (btn) => btn.textContent?.includes("Join gates"),
    );
    expect(petriTab).toBeTruthy();
    expect(petriTab!.closest('[class*="min-h-11"]')).not.toBeNull();

    await act(async () => {
      petriTab!.click();
    });

    expect(container.querySelector('[data-testid="campaign-petri-net-view"]')).not.toBeNull();
    expect(container.querySelector(".aui-petri-net")).not.toBeNull();
    await act(async () => { vi.advanceTimersByTime(300); });
    expect(container.textContent).toContain("Awaiting gate");
    expect(vi.getTimerCount()).toBe(0);

    // Opening a gated step must not offer anything that reads as a real approval.
    const gateStep = Array.from(container.querySelectorAll<HTMLButtonElement>(".aui-petri-net-step")).find(
      (btn) => btn.textContent?.includes("Merge gate"),
    )!;
    await act(async () => { gateStep.click(); });
    expect(container.querySelector(".aui-petri-net-detail-actions, .aui-petri-net-fire-btn, .aui-petri-net-ctrl-btn")).toBeNull();
    expect(container.textContent).not.toMatch(/Approve/);
  });
});
