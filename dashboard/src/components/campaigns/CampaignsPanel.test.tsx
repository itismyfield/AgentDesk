// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { getCampaign, getCampaignDetail, getCampaigns, setCampaignAutoQueue, updateCampaignNode, type Campaign } from "../../api/campaigns";
import { ApiRequestError } from "../../api/httpClient";
import { STORAGE_KEYS } from "../../lib/storageKeys";
import CampaignsPanel from "./CampaignsPanel";
import { makeCampaignNode, makeLargeCampaign } from "./campaignTestFixtures";

vi.mock("../../api/campaigns", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../api/campaigns")>()),
  getCampaigns: vi.fn(), getCampaign: vi.fn(), getCampaignDetail: vi.fn(), updateCampaignNode: vi.fn(), setCampaignAutoQueue: vi.fn(),
  campaignReadMark: () => 1, // the mocked list reads are numbered 1
}));
// Server campaigns have their own tests; here the panel shows legacy campaigns only.
vi.mock("../../api/serverCampaigns", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../api/serverCampaigns")>()),
  getServerCampaignSummaries: vi.fn().mockResolvedValue([]),
}));
vi.mock("../../api/serverCampaignPipeline", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../api/serverCampaignPipeline")>()),
  getDefaultPipelineTemplate: vi.fn().mockResolvedValue({
    template: { id: "campaign-development-9", version: 1 },
    pipeline: { start: "plan", states: [{ id: "plan", kind: "agent_task", title: "Plan" }], transitions: [], events: [] },
  }),
}));
vi.mock("@xyflow/react", () => ({
  ReactFlow: ({ nodes, onNodesChange }: { nodes: Array<{ id: string; domAttributes?: object }>; onNodesChange?: (changes: unknown[]) => void }) => (
    <div data-graph-nodes={nodes.length}>
      Task graph
      {nodes.map((node) => <button key={node.id} data-graph-node={node.id} {...node.domAttributes} onClick={() => onNodesChange?.([{ type: "select", id: node.id, selected: true }])} />)}
    </div>
  ),
  Background: () => null,
  Controls: () => null,
  MarkerType: { ArrowClosed: "closed" },
  Position: { Right: "right", Left: "left" },
}));

const campaign: Campaign = {
  id: "ongoing",
  title: "Long campaign",
  description: "Recover after compaction",
  status: "active",
  round: 3,
  revision: 5,
  auto_queue: false,
  created_at: "2026-09-20T00:00:00Z",
  updated_at: "2026-09-20T00:00:00Z",
  nodes: [
    {
      id: "review",
      title: "Review current head",
      status: "running",
      stage: "review",
      group: null,
      round: 3,
      assignee: "reviewer",
      session_id: "session-42",
      provider: "codex",
      dependencies: [],
      issue_url: null,
      pr_url: null,
      head_sha: "abc123",
      evidence: ["Unit tests passed"],
      next_action: "Inspect the latest diff",
      blocker: null,
      summary: null,
      benefit: null,
      post_merge_hold: null,
      updated_at: "2026-09-20T00:00:00Z",
      details: "",
      acceptance: [],
      findings: [],
      evidence_records: [],
    },
  ],
};
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  window.history.replaceState(null, "", "/campaigns"); // a selection written to the URL must not leak into the next test
  const storage = new Map<string, string>();
  Object.defineProperty(window, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
      clear: () => storage.clear(),
    },
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [campaign],
    live: {}, read: 1,
  });
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});
async function render() {
  await act(async () => root.render(<CampaignsPanel language="en" />));
}
// The task details open in a docked pane (or a sheet) outside the panel, so buttons and details are read from the page.
function button(label: string) {
  return Array.from(document.querySelectorAll("button")).find((value) => value.textContent === label || value.getAttribute("aria-label") === label)!;
}
const taskOpener = (id: string) => container.querySelector<HTMLButtonElement>(`[data-task-id="${id}"]`);
/** Opens a task from wherever the overview shows it: a running card, an attention row or a status list. */
async function selectTask(id = "review") {
  const more = () => Array.from(container.querySelectorAll("button")).filter((value) => /^Show (all )?\d+ (more|running)$/.test(value.textContent ?? ""));
  for (const value of more()) if (!taskOpener(id)) await act(async () => value.click());
  for (const chip of Array.from(container.querySelectorAll<HTMLButtonElement>(".campaign-status-chips button"))) {
    if (taskOpener(id)) break;
    if (chip.getAttribute("aria-expanded") !== "true") await act(async () => chip.click());
    for (const value of more()) if (!taskOpener(id)) await act(async () => value.click());
  }
  await act(async () => taskOpener(id)!.click());
}
const card = (id: string) => container.querySelector<HTMLButtonElement>(`[data-campaign-key="legacy:${id}"]`)!;
const page = () => document.body.textContent ?? "";
async function typeValue(input: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const prototype = input.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  await act(async () => {
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

it("restores the selected campaign and exposes the durable continuation checkpoint", async () => {
  const other = { ...campaign, id: "other", title: "Other", nodes: [] };
  window.localStorage.setItem(STORAGE_KEYS.dashboardActiveCampaign, JSON.stringify(campaign.id));
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [other, campaign],
    live: {}, read: 1,
  });
  await render();
  expect(card("ongoing").getAttribute("aria-current")).toBe("true");
  expect(container.querySelector(".campaign-detail-status")?.textContent).toBe("Running · 1 running");
  expect(document.querySelector(".campaign-node-detail")).toBeNull();
  await selectTask();
  expect(page()).toContain("session-42");
  expect(page()).toContain("Inspect the latest diff");
});

it("retains the prior checkpoint and explicitly marks a failed refresh", async () => {
  await render();
  await selectTask();
  vi.mocked(getCampaigns).mockRejectedValue(new Error("Offline"));
  await act(async () => button("Refresh").click());
  expect(page()).toContain("Showing the previous snapshot");
  expect(page()).toContain("Inspect the latest diff");
});

it("shows an empty state and distinguishes initial fetch failure", async () => {
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [], live: {}, read: 1 });
  await render();
  expect(page()).toContain("No campaigns yet");
  vi.mocked(getCampaigns).mockRejectedValue(new Error("Forbidden"));
  await act(async () => button("Refresh").click());
  expect(document.querySelector('[role="alert"]')?.textContent).toContain("Forbidden");
  expect(page()).not.toContain("No campaigns yet");
});

it("preserves the edit revision and the draft when another session changes the campaign", async () => {
  await render();
  await selectTask();
  await act(async () => button("Edit task").click());
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [{ ...campaign, revision: 6 }],
    live: {}, read: 1,
  });
  await act(async () => button("Refresh").click());
  vi.mocked(updateCampaignNode).mockRejectedValue(new ApiRequestError("conflict", { status: 409 }));
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[0][0].revision).toBe(5);
  expect(document.querySelector('[role="alert"]')?.textContent).toContain("changed elsewhere");
  expect(document.querySelector("textarea")?.value).toBe("Inspect the latest diff");
});

it("shows a 120-task campaign as running cards, attention rows and status lists without a full graph", async () => {
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [makeLargeCampaign()], live: {}, read: 1 });
  await render();
  expect(container.querySelector("[data-graph-nodes]")).toBeNull();
  expect(container.querySelector(".campaign-detail-status")?.textContent).toBe("Running · 20 running, 20 blocked, 20 failed");
  expect(container.querySelectorAll(".campaign-task-card")).toHaveLength(6);
  await act(async () => button("Show all 20 running").click());
  expect(container.querySelectorAll(".campaign-task-card")).toHaveLength(20);
  expect(container.querySelector(".campaign-attention")?.textContent).toContain("Blocked or failed 40");
  expect(container.querySelectorAll(".campaign-attention .campaign-task-row")).toHaveLength(3);
  const chips = Array.from(container.querySelectorAll(".campaign-status-chips button"), (chip) => chip.textContent);
  expect(chips).toEqual(["Pending 20", "Completed 20", "Skipped 20", "Failed 20"]);
  await act(async () => container.querySelector<HTMLButtonElement>(".campaign-status-chips button")!.click());
  expect(container.querySelectorAll('[role="list"][aria-label="Pending"] .campaign-task-row')).toHaveLength(8);
  await act(async () => button("Show 12 more").click());
  expect(container.querySelectorAll('[role="list"][aria-label="Pending"] .campaign-task-row')).toHaveLength(20);
});

it("marks only post-merge held tasks with a hold badge in the task list", async () => {
  const large = makeLargeCampaign();
  large.nodes[0] = { ...large.nodes[0], post_merge_hold: "release deploy, then 24h relay observation" };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [large], live: {}, read: 1 });
  await render();
  await act(async () => container.querySelector<HTMLButtonElement>(".campaign-status-chips button")!.click());
  const held = (id: string) => container.querySelector(`.campaign-task-row[data-node-id="${id}"]`)?.textContent ?? "";
  expect(held(large.nodes[0].id)).toContain("On hold: post-merge work");
  expect(held(large.nodes[6].id)).not.toContain("On hold");
});

it("preserves the selection and a task edit draft across polls, task changes and campaign switches", async () => {
  const large = makeLargeCampaign();
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [large, campaign],
    live: {}, read: 1,
  });
  await render();
  await selectTask("task-31");
  await act(async () => button("Edit task").click());
  const groupInput = Array.from(document.querySelectorAll("form label"))
    .find((label) => label.textContent?.startsWith("Group"))!
    .querySelector("input")!;
  await typeValue(groupInput, "Gateway follow-up");
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Close details"]')!.click());
  await selectTask("task-32");
  await selectTask("task-31");
  expect(document.querySelector("form")?.textContent).toContain("This draft stays available");
  expect(Array.from(document.querySelectorAll("form input")).some((input) => (input as HTMLInputElement).value === "Gateway follow-up")).toBe(true);
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [{ ...large, revision: 6 }, campaign],
    live: {}, read: 1,
  });
  await act(async () => button("Refresh").click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Task 31");
  await act(async () => card(campaign.id).click());
  expect(document.querySelector(".campaign-node-detail")).toBeNull();
  await act(async () => card(large.id).click());
  await selectTask("task-31");
  vi.mocked(updateCampaignNode).mockRejectedValue(new ApiRequestError("conflict", { status: 409 }));
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[0][0].revision).toBe(5);
  expect(vi.mocked(updateCampaignNode).mock.calls[0][1].group).toBe("Gateway follow-up");
  expect(page()).toContain("changed elsewhere");
});

it("opens a group's task graph from the connections graph and a task from it, and closing the task returns to its card", async () => {
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [makeLargeCampaign()], live: {}, read: 1 });
  await render();
  await act(async () => button("Connections").click());
  expect(container.querySelector("[data-graph-nodes]")?.getAttribute("data-graph-nodes")).toBe("4");
  await act(async () => container.querySelector<HTMLButtonElement>('[data-graph-node="campaign-group:Gateway"]')!.click());
  await act(async () => button("Open group").click());
  // Gateway's 30 tasks and the task before it and after it in the neighbouring groups.
  expect(container.querySelector("[data-graph-nodes]")?.getAttribute("data-graph-nodes")).toBe("32");
  await act(async () => container.querySelector<HTMLButtonElement>('[data-graph-node="task-30"]')!.click());
  await act(async () => button("Open task details").click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Task 30");
  // The group's graph stays while the task is open, so closing it lands on the card that opened it.
  await act(async () => button("Close details").click());
  expect(document.activeElement?.getAttribute("data-task-id")).toBe("task-30");
});

it("keeps an auto-run save that could not be confirmed, or is still pending, across a switch to Connections and back", async () => {
  vi.mocked(setCampaignAutoQueue).mockRejectedValueOnce(new Error("Offline")).mockReturnValueOnce(new Promise(() => {}));
  vi.mocked(getCampaign).mockRejectedValueOnce(new Error("Offline")).mockResolvedValueOnce(campaign);
  await render();
  const control = () => container.querySelector<HTMLElement>(".campaign-auto-queue [role=switch], button.campaign-auto-queue")!;
  const roundTrip = async () => { await act(async () => button("Connections").click()); await act(async () => button("Overview").click()); };
  await act(async () => control().click());
  await roundTrip();
  expect([control().dataset.state, control().textContent]).toEqual(["unknown", "Check auto-run"]);
  await act(async () => control().click()); // the read-back answers, then a save that never answers
  await act(async () => control().click());
  await roundTrip();
  expect(control().matches(":disabled")).toBe(true);
});

it("finds a task outside every preview by its session or node id and opens it", async () => {
  const nodes = Array.from({ length: 431 }, (_, index) => makeCampaignNode(`task-${index}`, { title: `Task ${index}`, status: index % 2 ? "completed" : "pending", session_id: `session-${index}` }));
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [{ ...campaign, nodes }], live: {}, read: 1 });
  await render();
  const found = () => Array.from(container.querySelectorAll('[aria-label="Found tasks"] [data-task-id]'), (row) => row.getAttribute("data-task-id"));
  await typeValue(container.querySelector<HTMLInputElement>('input[aria-label="Find a task"]')!, "session-417");
  expect(found()).toEqual(["task-417"]);
  await typeValue(container.querySelector<HTMLInputElement>('input[aria-label="Find a task"]')!, "TASK-430");
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="Found tasks"] [data-task-id="task-430"]')!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Task 430");
});

it("does not discard a newer draft when an older save resolves after switching away and back", async () => {
  const twoTasks = {
    ...campaign,
    nodes: [...campaign.nodes, { ...campaign.nodes[0], id: "other", title: "Other task" }],
  };
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [twoTasks],
    live: {}, read: 1,
  });
  let resolveSave!: (value: Campaign) => void;
  vi.mocked(updateCampaignNode).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        resolveSave = resolve;
      }),
  );
  await render();
  await selectTask();
  await act(async () => button("Edit task").click());
  await typeValue(document.querySelector("textarea")!, "first saved text");
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[0][1].next_action).toBe("first saved text");
  await selectTask("other");
  await selectTask();
  await typeValue(document.querySelector("textarea")!, "NEW UNSAVED DRAFT");
  await act(async () =>
    resolveSave({
      ...twoTasks,
      revision: 6,
      nodes: [{ ...twoTasks.nodes[0], next_action: "first saved text" }, twoTasks.nodes[1]],
    }),
  );
  expect(document.querySelector("form")).not.toBeNull();
  expect(document.querySelector("textarea")?.value).toBe("NEW UNSAVED DRAFT");
  await act(async () => button("Cancel").click());
  expect(document.querySelector("form")).toBeNull();
  expect(document.querySelector(".campaign-next")?.textContent).toContain("first saved text");
});

it("never regresses a newer polled revision when an older save response arrives", async () => {
  let resolveSave!: (value: Campaign) => void;
  vi.mocked(updateCampaignNode).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        resolveSave = resolve;
      }),
  );
  await render();
  await selectTask();
  await act(async () => button("Edit task").click());
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  const latest = {
    ...campaign,
    revision: 9,
    nodes: [{ ...campaign.nodes[0], next_action: "Newer authoritative checkpoint" }],
  };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [latest], live: {}, read: 1 });
  await act(async () => button("Refresh").click());
  await act(async () => resolveSave({ ...campaign, revision: 6 }));
  expect(document.querySelector("form")).toBeNull();
  expect(document.querySelector(".campaign-next")?.textContent).toContain("Newer authoritative checkpoint");
  // A stale read response is fenced too, regardless of its request arrival order.
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [{ ...campaign, revision: 7 }],
    live: {}, read: 1,
  });
  await act(async () => button("Refresh").click());
  expect(document.querySelector(".campaign-next")?.textContent).toContain("Newer authoritative checkpoint");
  await act(async () => button("Edit task").click());
  vi.mocked(updateCampaignNode).mockResolvedValue(latest);
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[1][0].revision).toBe(9);
});

it("opens the existing task details from a running card on the first screen", async () => {
  await render();
  expect(document.querySelector(".campaign-node-detail")).toBeNull();
  await act(async () => container.querySelector<HTMLButtonElement>('[data-glance-id="review"]')!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toBe("Review current head");
  expect(page()).toContain("session-42");
});

it("shows what the issue card is doing next to the ledger status without sending it back on save", async () => {
  const linked = {
    ...campaign,
    nodes: [
      {
        ...campaign.nodes[0],
        status: "pending" as const,
        issue_url: "https://github.com/o/r/issues/7",
      },
    ],
  };
  const live = {
    card_id: "card-7",
    card_status: "review",
    dispatch_type: "review",
    dispatch_status: "dispatched",
    session_status: "turn_active",
    session_seen_at: "2026-09-27T12:00:00Z",
    running: true,
    queue_status: "dispatched",
  };
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [linked],
    live: { ongoing: { review: live } }, read: 1,
  });
  await render();
  expect(page()).toContain("Running tasks 1");
  await selectTask();
  expect(container.querySelector('[data-task-id="review"] .campaign-live')?.textContent).toBe("Review running");
  expect(document.querySelector(".campaign-inspector-header")?.textContent).toContain("#7");
  const detail = document.querySelector(".campaign-live-detail")!;
  expect(detail.textContent).toContain("Review");
  expect(detail.textContent).toContain("Working");
  expect(detail.textContent).toContain("Started by auto-queue");
  await act(async () => button("Edit task").click());
  vi.mocked(updateCampaignNode).mockResolvedValue({ ...linked, revision: 6 });
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[0][1]).not.toHaveProperty("card_status");
});

it("does not call a dispatch running when no session is working on it", async () => {
  const linked = {
    ...campaign,
    nodes: [
      {
        ...campaign.nodes[0],
        status: "pending" as const,
        issue_url: "https://github.com/o/r/issues/7",
      },
    ],
  };
  const live = {
    card_id: "card-7",
    card_status: "review",
    dispatch_type: "review",
    dispatch_status: "dispatched",
    session_status: null,
    session_seen_at: null,
    running: false,
    queue_status: null,
  };
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [linked],
    live: { ongoing: { review: live } }, read: 1,
  });
  await render();
  expect(page()).toContain("Running tasks 0");
  await selectTask();
  expect(container.querySelector(".campaign-task-row .campaign-live")?.textContent).toBe("Review assigned");
  expect(document.querySelector(".campaign-live-detail")?.textContent).toContain("No session on it");
});

it.each(["pending", "completed"])("shows the working implementation on a pending node when the latest consultation is %s", async (dispatchStatus) => {
  vi.stubEnv("TZ", "America/New_York"); // times still read in KST
  const linked = {
    ...campaign,
    nodes: [{ ...campaign.nodes[0], status: "pending" as const }],
  };
  const live = {
    card_id: "card-7",
    card_status: "review",
    dispatch_id: "D2",
    dispatch_type: "consultation",
    dispatch_status: dispatchStatus,
    session_status: "idle",
    session_seen_at: "2026-09-27T12:00:00Z",
    running: true,
    queue_status: "pending",
    working_dispatch_id: "D1",
    working_dispatch_type: "implementation",
    working_session_id: "42",
    working_session_status: "turn_active",
    working_session_seen_at: "2026-09-29T12:00:00Z",
  };
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [linked],
    live: { ongoing: { review: live } }, read: 1,
  });
  await render();
  expect(page()).toContain("Running tasks 1");
  expect(page()).not.toContain("Nothing is running right now.");
  expect(container.querySelector("[data-glance-id] .campaign-live")?.textContent).toBe("Implementation running");
  await selectTask();
  const detail = document.querySelector(".campaign-live-detail")!;
  expect(detail.textContent).toContain("Running dispatch");
  expect(detail.textContent).toContain("Implementation running");
  expect(detail.textContent).toContain("Working");
  expect(detail.textContent).toContain("Sep 29, 09:00 PM"); // the dashboard's language, in KST
  expect(detail.textContent).not.toContain("Consultation running");
  expect(detail.textContent).not.toContain("Idle");
  expect(detail.textContent).not.toContain("Sep 27");
  vi.unstubAllEnvs();
});

it("reads the campaign list once and then polls only the shown campaign, and none while the page is hidden", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const polled = { ...campaign, revision: 6, nodes: [{ ...campaign.nodes[0], next_action: "Polled checkpoint" }] };
  vi.mocked(getCampaignDetail).mockResolvedValue({ campaign: polled, live: {}, read: 2 });
  try {
    await render();
    await act(async () => { vi.advanceTimersByTime(15_000); });
    expect(getCampaigns).toHaveBeenCalledTimes(1);
    expect(getCampaignDetail).toHaveBeenCalledExactlyOnceWith("ongoing");
    await selectTask();
    expect(document.querySelector(".campaign-next")?.textContent).toContain("Polled checkpoint");
    Object.defineProperty(document, "visibilityState", { configurable: true, get: () => "hidden" });
    await act(async () => { vi.advanceTimersByTime(45_000); });
    expect(getCampaignDetail).toHaveBeenCalledTimes(1);
    Reflect.deleteProperty(document, "visibilityState");
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    expect(getCampaignDetail).toHaveBeenCalledTimes(2);
  } finally {
    vi.useRealTimers(); Reflect.deleteProperty(document, "visibilityState");
  }
});

it("shows a task number once, and the stage as one line under the title", async () => {
  const numbered = { ...campaign, nodes: [{ ...campaign.nodes[0], status: "pending" as const, title: "#7 Review current head", issue_url: "https://github.com/o/r/issues/7", stage: "Absorbed into #7272 acceptance" }] };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [numbered], live: {}, read: 1 });
  await render();
  await act(async () => container.querySelector<HTMLButtonElement>(".campaign-status-chips button")!.click());
  const row = container.querySelector(".campaign-task-row")!;
  expect(row.querySelector(".campaign-task-id")?.textContent).toBe("#7");
  expect(row.querySelector("strong")?.textContent).toBe("Review current head");
  expect(row.querySelector(".campaign-task-title .campaign-task-stage")?.textContent).toBe("Absorbed into #7272 acceptance");
});

it("reads the shown campaign in full right after the summary list and notes the details still loading", async () => {
  const summary = { ...campaign, nodes_partial: true, nodes: campaign.nodes.map((node) => ({ ...node, details: "" })) };
  const full = { ...campaign, nodes: campaign.nodes.map((node) => ({ ...node, details: "Stored notes" })) };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [summary], live: {}, read: 1 });
  let finish: (value: Awaited<ReturnType<typeof getCampaignDetail>>) => void = () => {};
  vi.mocked(getCampaignDetail).mockReturnValue(new Promise((resolve) => { finish = resolve; }));
  await render();
  expect(getCampaignDetail).toHaveBeenCalledWith("ongoing");
  await selectTask();
  expect(page()).toContain("Loading details and verification records");
  await act(async () => finish({ campaign: full, live: {}, read: 2 }));
  expect(page()).toContain("Stored notes");
  expect(page()).not.toContain("Loading details and verification records");
  expect(getCampaignDetail).toHaveBeenCalledOnce();
});

it("opens a task in a pane docked beside the overview and gives focus back to its card on close", async () => {
  await render();
  const pane = () => document.querySelector<HTMLElement>('aside[aria-label="Selected task"]');
  expect(pane()).toBeNull();
  await selectTask();
  expect(pane()?.querySelector(".campaign-node-detail h3")?.textContent).toBe("Review current head");
  const opener = taskOpener("review")!;
  expect(opener.getAttribute("aria-current")).toBe("true");
  expect(opener.getAttribute("aria-controls")).toBe(pane()!.id);
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Close details"]')!.click());
  expect(pane()).toBeNull();
  expect(opener.getAttribute("aria-current")).toBeNull();
  expect(document.activeElement).toBe(opener);
});

it("filters campaigns by title or ID from the list search box", async () => {
  const alpha = { ...campaign, id: "alpha-dag", title: "Alpha release" };
  const beta = { ...campaign, id: "beta-ops", title: "Beta rollout" };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [alpha, beta], live: {}, read: 1 });
  await render();
  const search = container.querySelector<HTMLInputElement>('input[aria-label="Search campaigns"]')!;
  await typeValue(search, "beta-ops");
  expect([...container.querySelectorAll("[data-campaign-key]")].map((el) => el.getAttribute("data-campaign-key"))).toEqual(["legacy:beta-ops"]);
  await typeValue(search, "nonexistent");
  expect(page()).toContain("No matching campaigns.");
});

it("syncs the active campaign detail sub-tab with view= in the URL while omitting the default overview tab", async () => {
  window.history.replaceState(null, "", "/campaigns?mode=legacy&campaign=ongoing&view=relations");
  await render();
  expect(container.querySelector(".campaign-relations")).not.toBeNull();
  expect(window.location.search).toBe("?mode=legacy&campaign=ongoing&view=relations");

  await act(async () => button("Stage board").click());
  expect(window.location.search).toBe("?mode=legacy&campaign=ongoing&view=board");

  await act(async () => button("Overview").click());
  expect(window.location.search).toBe("?mode=legacy&campaign=ongoing");
});

it("switches Connections to HandoffSwimlanes and opens a selected task from a lane", async () => {
  const multi = {
    ...campaign,
    nodes: [
      makeCampaignNode("g1", { title: "Gateway spec", group: "Gateway", status: "completed" }),
      makeCampaignNode("r1", { title: "Relay handoff", group: "Relay", status: "blocked", dependencies: ["g1"], blocker: "Waiting on schema" }),
    ],
  };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [multi], live: {}, read: 1 });
  await render();
  await act(async () => button("Connections").click());
  await act(async () => button("Swimlanes").click());
  const swimlanes = container.querySelector(".aui-handoff-swimlanes");
  expect(swimlanes).not.toBeNull();
  expect(swimlanes?.textContent).toContain("Gateway");
  expect(swimlanes?.textContent).toContain("Relay handoff");
  await act(async () => swimlanes!.querySelector<HTMLButtonElement>('[data-item="r1"]')!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Relay handoff");
});

it("renders AgentStateMachine and AgentMetroMap for ledger campaigns with running tasks in the Pipeline tab", async () => {
  await render();
  expect(container.querySelector('[aria-label="Summary"]')?.textContent).toContain("Running with PR");
  expect(container.querySelector('[aria-label="Summary"]')?.textContent).not.toContain("Done");
  await act(async () => button("Pipeline").click());
  expect(container.querySelector(".aui-agent-state-machine")).not.toBeNull();
  expect(container.querySelector(".aui-agent-metro-map")).toBeNull();
  expect(page()).toContain("Preview built-in 9-stage template");
  const metroTab = Array.from(container.querySelectorAll<HTMLButtonElement>("[role=\"tab\"]")).find((b) => b.textContent?.includes("Active map"))!;
  await act(async () => metroTab.click());
  expect(container.querySelector(".aui-agent-state-machine")).toBeNull();
  expect(container.querySelector(".aui-agent-metro-map")).not.toBeNull();
});

it("defaults large campaign swimlanes (>24 tasks) to active-only, hides finished lanes, and toggles to all tasks", async () => {
  const nodes = [
    ...Array.from({ length: 24 }, (_, i) => makeCampaignNode(`done-${i}`, { title: `Done ${i}`, group: "FinishedGroup", status: "completed" })),
    makeCampaignNode("run-1", { title: "Active relay", group: "ActiveGroup", status: "running", dependencies: ["done-0"] }),
  ];
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [{ ...campaign, nodes }], live: {}, read: 1 });
  await render();
  await act(async () => button("Connections").click());
  await act(async () => button("Swimlanes").click());
  expect(container.querySelector('[data-testid="swimlanes-filter-caption"]')?.textContent).toContain("Hiding 1 completed/skipped groups and 24 tasks.");
  const swimlanes = container.querySelector(".aui-handoff-swimlanes")!;
  expect(swimlanes.textContent).toContain("ActiveGroup");
  expect(swimlanes.textContent).not.toContain("FinishedGroup");
  await act(async () => button("All (25)").click());
  expect(container.querySelector('[data-testid="swimlanes-filter-caption"]')).toBeNull();
  expect(container.querySelector(".aui-handoff-swimlanes")?.textContent).toContain("FinishedGroup");
});

it("falls back to a right-side slide-over Drawer when docking would leave < 520px main width and docks inline when wide", async () => {
  const originalInnerWidth = window.innerWidth;
  let detailRect: DOMRect = {
    x: 560,
    y: 80,
    top: 80,
    left: 560,
    right: 1248,
    bottom: 900,
    width: 688,
    height: 820,
    toJSON: () => ({}),
  };
  Object.defineProperty(window, "innerWidth", { configurable: true, writable: true, value: 1280 });
  const rectSpy = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    if (this.classList?.contains("campaign-detail")) return detailRect;
    return { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON: () => ({}) } as DOMRect;
  });

  try {
    const withDone = {
      ...campaign,
      nodes: [
        campaign.nodes[0],
        makeCampaignNode("done-1", { title: "Completed item", status: "completed", stage: "done" }),
      ],
    };
    vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [withDone], live: {}, read: 1 });
    await render();
    await selectTask("review");

    // At 1280px with left=560: dock width=384, remaining main width = (1280 - 384 - 16) - 560 = 320 < 520 -> slide-over Drawer
    expect(document.querySelector('aside[aria-label="Selected task"]')).toBeNull();
    expect(container.querySelector<HTMLElement>(".campaign-detail")?.style.paddingRight).toBe("");
    const slideOver = document.querySelector<HTMLElement>('[role="dialog"][aria-label="Selected task"]');
    expect(slideOver).not.toBeNull();
    expect(slideOver?.hasAttribute("data-docked")).toBe(false);
    expect(slideOver?.className).toContain("fixed");
    expect(slideOver?.className).toContain("right-0");
    expect(slideOver?.querySelector(".campaign-node-detail h3")?.textContent).toBe("Review current head");

    // Widen to 1728px with left=560: dock width=480, remaining main width = (1728 - 480 - 16) - 560 = 672 >= 520 -> docked <aside>
    Object.defineProperty(window, "innerWidth", { configurable: true, writable: true, value: 1728 });
    detailRect = {
      x: 560,
      y: 80,
      top: 80,
      left: 560,
      right: 1696,
      bottom: 900,
      width: 1136,
      height: 820,
      toJSON: () => ({}),
    };
    await act(async () => {
      window.dispatchEvent(new Event("resize"));
      await new Promise((resolve) => requestAnimationFrame(() => resolve(undefined)));
    });

    const dockedAside = document.querySelector<HTMLElement>('aside[aria-label="Selected task"]');
    expect(dockedAside).not.toBeNull();
    expect(dockedAside?.style.width).toBe("480px");
    expect(dockedAside?.querySelector("[data-docked] .campaign-node-detail h3")?.textContent).toBe("Review current head");
    expect(container.querySelector<HTMLElement>(".campaign-detail")?.style.paddingRight).not.toBe("");

    // Also verify toolbar size="sm" alignment in Connections and folded done column polish in Stage board
    await act(async () => button("Connections").click());
    expect(container.querySelector('.campaign-node-picker [data-size="sm"]')).not.toBeNull();
    expect(container.querySelector('.campaign-relations header button[data-size="sm"][data-variant="secondary"]')).not.toBeNull();

    await act(async () => button("Stage board").click());
    const foldedCol = container.querySelector<HTMLElement>("[data-folded-column]");
    expect(foldedCol?.className).toContain("max-w-[10.5rem]");
    const showLatestBtn = foldedCol?.querySelector<HTMLButtonElement>("button");
    expect(showLatestBtn?.className).toContain("whitespace-nowrap");
  } finally {
    rectSpy.mockRestore();
    Object.defineProperty(window, "innerWidth", { configurable: true, writable: true, value: originalInnerWidth });
  }
});

it("filters tasks by group from the Overview progress track and opens Wave GanttTimeline in Connections", async () => {
  const multi = {
    ...campaign,
    nodes: [
      makeCampaignNode("g1", { title: "Gateway schema", group: "Gateway", status: "completed" }),
      makeCampaignNode("r1", { title: "Relay worker", group: "Relay", status: "running", dependencies: ["g1"] }),
      makeCampaignNode("r2", { title: "Relay rollout", group: "Relay", status: "pending", dependencies: ["r1"] }),
    ],
  };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [multi], live: {}, read: 1 });
  await render();

  // Overview renders ProjectProgressCard with group radio cards
  const progressRegion = container.querySelector('[aria-label="Overall and group progress"]');
  expect(progressRegion).not.toBeNull();
  expect(progressRegion?.textContent).toContain("33%");

  const relayCard = container.querySelector<HTMLButtonElement>('[data-group-card="Relay"]')!;
  expect(relayCard).not.toBeNull();
  await act(async () => relayCard.click());
  expect(container.querySelector('[role="list"][aria-label="Relay tasks"]')).not.toBeNull();
  await act(async () => container.querySelector<HTMLButtonElement>('[role="list"][aria-label="Relay tasks"] [data-task-id="r2"]')!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Relay rollout");
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Close details"]')!.click());

  // Switch Connections to Wave GanttTimeline
  await act(async () => button("Connections").click());
  await act(async () => button("Timeline").click());
  const gantt = container.querySelector(".aui-gantt-timeline-root");
  expect(gantt).not.toBeNull();
  expect(gantt?.getAttribute("data-embedded")).toBe("true");
  expect(gantt?.getAttribute("data-axis")).toBe("wave");
  expect(gantt?.textContent).toContain("Wave 1");
  expect(gantt?.textContent).toContain("Wave 3");

  // Completed-only Gateway group starts folded with 100% summary bar; clicking Relay worker bar opens details
  expect(gantt?.querySelector('.aui-gantt-timeline-lane-summary.is-folded[aria-label="Gateway, 100%"]')).not.toBeNull();
  await act(async () => gantt!.querySelector<HTMLButtonElement>('button.aui-gantt-timeline-bar[data-task-id="r1"]')!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Relay worker");
});
