// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { BrowserRouter } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { getCampaignDetail, getCampaigns, updateCampaignNode, type Campaign } from "../../api/campaigns";
import { ApiRequestError } from "../../api/httpClient";
import { WorkspaceSwitcher } from "../projects/WorkspaceSwitcher";
import { ProjectScopeProvider } from "../projects/workspaces";
import CampaignsPanel from "./CampaignsPanel";
import { makeCampaignNode, makeLargeCampaign } from "./campaignTestFixtures";

vi.mock("../../api/campaigns", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../api/campaigns")>()),
  getCampaigns: vi.fn(), getCampaignDetail: vi.fn(), updateCampaignNode: vi.fn(),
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
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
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
    live: {},
  });
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.mocked(getCampaignDetail).mockReset();
  vi.useRealTimers();
});
const at = (id: string, rest = "") => `/projects?mode=legacy&campaign=${id}${rest}`;
async function render(url = at("ongoing")) {
  window.history.replaceState(null, "", url);
  await act(async () => root.render(<BrowserRouter><CampaignsPanel language="en" /></BrowserRouter>));
}
async function go(url: string) {
  await act(async () => {
    window.history.pushState({ key: url }, "", url);
    window.dispatchEvent(new PopStateEvent("popstate", { state: window.history.state }));
  });
}
async function poll(next: Campaign | Error) {
  if (next instanceof Error) vi.mocked(getCampaignDetail).mockRejectedValue(next);
  else vi.mocked(getCampaignDetail).mockResolvedValue({ campaign: next, live: {} });
  await act(async () => { vi.advanceTimersByTime(60_000); });
}
// The task details open in a docked pane (or a sheet) outside the panel, so buttons and details are read from the page.
function button(label: string) {
  return Array.from(document.querySelectorAll("button")).find((value) => value.textContent === label || value.getAttribute("aria-label") === label)!;
}
const taskOpener = (id: string) => container.querySelector<HTMLButtonElement>(`[data-task-id="${id}"]`);
async function selectTask(id = "review") {
  for (const header of Array.from(container.querySelectorAll<HTMLButtonElement>("[data-task-section]"))) {
    if (taskOpener(id)) break;
    if (header.getAttribute("aria-expanded") !== "true") await act(async () => header.click());
    for (;;) {
      const more = Array.from(header.parentElement!.querySelectorAll("button")).find((value) => /^Show \d+ more$/.test(value.textContent ?? ""));
      if (taskOpener(id) || !more) break;
      await act(async () => more.click());
    }
  }
  await act(async () => taskOpener(id)!.click());
}
const sections = () => Array.from(container.querySelectorAll<HTMLElement>("[data-task-section]"), (header) => header.textContent);
const rows = () => Array.from(container.querySelectorAll<HTMLElement>("[data-testid=project-task-list] [data-task-id]"), (row) => row.dataset.taskId);
const page = () => document.body.textContent ?? "";
async function typeValue(input: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const prototype = input.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  await act(async () => {
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

it("lists the projects with one progress rule and opens one from its row", async () => {
  const other = { ...campaign, id: "other", title: "Other", status: "completed" as const, nodes: [makeCampaignNode("d", { status: "completed" }), makeCampaignNode("s", { status: "skipped" })] };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [other, campaign], live: {} });
  await render("/projects");
  const row = (id: string) => container.querySelector<HTMLAnchorElement>(`[data-campaign-key="legacy:${id}"]`)!;
  expect(row("other").textContent).toContain("100%");
  expect(row("ongoing").textContent).toContain("0%");
  expect(container.querySelector("[data-testid=project-task-list]")).toBeNull();
  await act(async () => row("ongoing").click());
  expect(window.location.search).toBe("?mode=legacy&campaign=ongoing");
  expect(container.querySelector(".campaign-detail-status")?.textContent).toBe("Running0%1 running · 0 waiting · 0 done");
  expect(document.querySelector(".campaign-node-detail")).toBeNull();
  await selectTask();
  expect(page()).toContain("session-42");
  expect(page()).toContain("Inspect the latest diff");
  await go("/projects");
  expect(document.querySelector(".campaign-node-detail")).toBeNull();
  expect(row("ongoing")).not.toBeNull();
  expect(window.location.search).toBe("");
});

it("says so when the linked project does not exist", async () => {
  vi.mocked(getCampaignDetail).mockRejectedValue(new ApiRequestError("Not found", { status: 404 }));
  await render(at("gone"));
  expect(page()).toContain("This project was not found.");
});

it("retains the prior checkpoint and explicitly marks a failed refresh", async () => {
  await render();
  await selectTask();
  await poll(new Error("Offline"));
  expect(page()).toContain("Showing the previous snapshot");
  expect(page()).toContain("Inspect the latest diff");
});

it("retries the open project itself and keeps its failure off the list", async () => {
  await render();
  await poll(new Error("Offline"));
  vi.mocked(getCampaignDetail).mockResolvedValue({ campaign: { ...campaign, revision: 6, title: "Back online" }, live: {} });
  await act(async () => button("Retry").click());
  expect(page()).toContain("Back online");
  expect(page()).not.toContain("Offline");
  expect(getCampaigns).toHaveBeenCalledTimes(1);
  await poll(new Error("Offline"));
  await go("/projects");
  expect(page()).not.toContain("Offline");
});

it("treats an open project as gone once the server says it was deleted", async () => {
  await render();
  await poll(new ApiRequestError("Not found", { status: 404 }));
  expect(page()).toContain("This project was not found.");
  expect(container.querySelector("[data-testid=campaign-delete-trigger]")).toBeNull();
  vi.mocked(getCampaignDetail).mockImplementation(async (id) => {
    if (id === "ongoing") throw new ApiRequestError("Not found", { status: 404 });
    return { campaign: { ...campaign, id, title: "Another project" }, live: {} };
  });
  await go(at("fresh"));
  expect(page()).toContain("Another project");
  await go(at("ongoing"));
  expect(page()).toContain("This project was not found.");
});

it("brings the workspace back with the browser history", async () => {
  window.localStorage.clear();
  window.history.replaceState(null, "", "/projects");
  await act(async () => root.render(
    <BrowserRouter>
      <ProjectScopeProvider digest={{ data: { legacy: [] }, failed: false, at: null }}>
        <WorkspaceSwitcher isKo={false} />
        <CampaignsPanel language="en" />
      </ProjectScopeProvider>
    </BrowserRouter>,
  ));
  const rows = () => container.querySelectorAll("[data-campaign-key]").length;
  const pop = (state: unknown) => act(async () => {
    window.history.replaceState(state, "", "/projects");
    window.dispatchEvent(new PopStateEvent("popstate", { state }));
  });
  const first = window.history.state;
  expect(rows()).toBeGreaterThan(0);
  await act(async () => container.querySelector<HTMLButtonElement>("[data-testid=workspace-switcher]")!.click());
  await act(async () => [...container.querySelectorAll<HTMLButtonElement>("[role=menuitemradio]")].find((item) => item.textContent?.includes("Daily"))!.click());
  const second = window.history.state;
  expect(rows()).toBe(0);
  await pop(first);
  expect(rows()).toBeGreaterThan(0);
  await pop(second);
  expect(rows()).toBe(0);
});

it("opens a project created after the list was read", async () => {
  await render();
  vi.mocked(getCampaignDetail).mockResolvedValue({ campaign: { ...campaign, id: "fresh", title: "Fresh project" }, live: {} });
  await go(at("fresh"));
  expect(page()).toContain("Fresh project");
  expect(page()).not.toContain("This project was not found.");
});

it("shows an empty state and distinguishes initial fetch failure", async () => {
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [], live: {} });
  await render("/projects");
  expect(page()).toContain("No projects in AgentDesk yet");
  vi.mocked(getCampaigns).mockRejectedValue(new Error("Forbidden"));
  await act(async () => root.unmount());
  root = createRoot(container);
  await render("/projects");
  expect(document.querySelector('[role="alert"]')?.textContent).toContain("Forbidden");
  expect(page()).not.toContain("No projects in AgentDesk yet");
});

it("preserves the edit revision and the draft when another session changes the campaign", async () => {
  await render();
  await selectTask();
  await act(async () => button("Edit task").click());
  await poll({ ...campaign, revision: 6 });
  vi.mocked(updateCampaignNode).mockRejectedValue(new ApiRequestError("conflict", { status: 409 }));
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[0][0].revision).toBe(5);
  expect(document.querySelector('[role="alert"]')?.textContent).toContain("changed elsewhere");
  expect(document.querySelector("textarea")?.value).toBe("Inspect the latest diff");
});

it("groups 120 tasks by what they need, folds finished ones and narrows them", async () => {
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [makeLargeCampaign()], live: {} });
  await render(at("large-campaign"));
  expect(container.querySelector("[data-graph-nodes]")).toBeNull();
  expect(container.querySelector(".campaign-detail-status")?.textContent).toBe("Running20%20 running · 20 waiting · 20 blocked · 20 failed · 20 done · 20 skipped");
  expect(sections()).toEqual(["Needs attention40", "Running20", "Pending20", "Completed20", "Skipped20"]);
  expect(rows()).toHaveLength(30 + 20 + 20);
  await act(async () => button("Show 10 more").click());
  expect(rows()).toHaveLength(80);
  await act(async () => container.querySelector<HTMLButtonElement>('button[aria-pressed="false"]')!.click());
  expect(sections()).toEqual(["Needs attention40"]);
});

it("marks only tasks with post-merge work left", async () => {
  const large = makeLargeCampaign();
  large.nodes[0] = { ...large.nodes[0], post_merge_hold: "release deploy, then 24h relay observation" };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [large], live: {} });
  await render(at("large-campaign"));
  expect(taskOpener(large.nodes[0].id)?.textContent).toContain("Post-merge work");
  expect(taskOpener(large.nodes[6].id)?.textContent).not.toContain("Post-merge work");
});

it("preserves the selection and a task edit draft across polls, task changes and campaign switches", async () => {
  const large = makeLargeCampaign();
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [large, campaign],
    live: {},
  });
  await render(at(large.id));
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
  await poll({ ...large, revision: 6 });
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Task 31");
  await go(at(campaign.id));
  expect(document.querySelector(".campaign-node-detail")).toBeNull();
  await go(at(large.id));
  await selectTask("task-31");
  vi.mocked(updateCampaignNode).mockRejectedValue(new ApiRequestError("conflict", { status: 409 }));
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[0][0].revision).toBe(5);
  expect(vi.mocked(updateCampaignNode).mock.calls[0][1].group).toBe("Gateway follow-up");
  expect(page()).toContain("changed elsewhere");
});

it("opens a group's task graph from the connections graph and a task from it, and closing the task returns to its card", async () => {
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [makeLargeCampaign()], live: {} });
  await render(at("large-campaign", "&view=relations"));
  await act(async () => button("Graph").click());
  expect(container.querySelector("[data-graph-nodes]")?.getAttribute("data-graph-nodes")).toBe("4");
  await act(async () => container.querySelector<HTMLButtonElement>('[data-graph-node="campaign-group:Gateway"]')!.click());
  await act(async () => button("Open group").click());
  expect(container.querySelector("[data-graph-nodes]")?.getAttribute("data-graph-nodes")).toBe("32");
  await act(async () => container.querySelector<HTMLButtonElement>('[data-graph-node="task-30"]')!.click());
  await act(async () => button("Open task details").click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Task 30");
  await act(async () => button("Close details").click());
  expect(document.activeElement?.getAttribute("data-task-id")).toBe("task-30");
});

it("finds a task outside every preview by its session or node id and opens it", async () => {
  const nodes = Array.from({ length: 431 }, (_, index) => makeCampaignNode(`task-${index}`, { title: `Task ${index}`, status: index % 2 ? "completed" : "pending", session_id: `session-${index}` }));
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [{ ...campaign, nodes }], live: {} });
  await render();
  await typeValue(container.querySelector<HTMLInputElement>('input[aria-label="Find a task"]')!, "session-417");
  expect(rows()).toEqual(["task-417"]);
  await typeValue(container.querySelector<HTMLInputElement>('input[aria-label="Find a task"]')!, "TASK-430");
  await act(async () => taskOpener("task-430")!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Task 430");
});

it("does not discard a newer draft when an older save resolves after switching away and back", async () => {
  const twoTasks = {
    ...campaign,
    nodes: [...campaign.nodes, { ...campaign.nodes[0], id: "other", title: "Other task" }],
  };
  vi.mocked(getCampaigns).mockResolvedValue({
    campaigns: [twoTasks],
    live: {},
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
  await poll(latest);
  await act(async () => resolveSave({ ...campaign, revision: 6 }));
  expect(document.querySelector("form")).toBeNull();
  expect(document.querySelector(".campaign-next")?.textContent).toContain("Newer authoritative checkpoint");
  await poll({ ...campaign, revision: 7 });
  expect(document.querySelector(".campaign-next")?.textContent).toContain("Newer authoritative checkpoint");
  await act(async () => button("Edit task").click());
  vi.mocked(updateCampaignNode).mockResolvedValue(latest);
  await act(async () => document.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })));
  expect(vi.mocked(updateCampaignNode).mock.calls[1][0].revision).toBe(9);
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
    live: { ongoing: { review: live } },
  });
  await render();
  expect(sections()).toEqual(["Running1"]);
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
    live: { ongoing: { review: live } },
  });
  await render();
  expect(sections()).toEqual(["Pending1"]);
  await selectTask();
  expect(taskOpener("review")?.querySelector(".campaign-live")?.textContent).toBe("Review assigned");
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
    live: { ongoing: { review: live } },
  });
  await render();
  expect(sections()).toEqual(["Running1"]);
  expect(taskOpener("review")?.querySelector(".campaign-live")?.textContent).toBe("Implementation running");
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

it("reads the list once, then only the open project once a minute, and nothing while the page is hidden", async () => {
  const polled = { ...campaign, revision: 6, nodes: [{ ...campaign.nodes[0], next_action: "Polled checkpoint" }] };
  await render();
  try {
    await poll(polled);
    expect(getCampaigns).toHaveBeenCalledTimes(1);
    expect(getCampaignDetail).toHaveBeenCalledExactlyOnceWith("ongoing");
    await selectTask();
    expect(document.querySelector(".campaign-next")?.textContent).toContain("Polled checkpoint");
    const back = () => act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
    await back();
    expect(getCampaignDetail).toHaveBeenCalledTimes(1);
    Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
    await act(async () => { vi.advanceTimersByTime(180_000); });
    expect(getCampaignDetail).toHaveBeenCalledTimes(1);
    Reflect.deleteProperty(document, "hidden");
    await back();
    expect(getCampaignDetail).toHaveBeenCalledTimes(2);
    expect(getCampaigns).toHaveBeenCalledTimes(1);
  } finally {
    Reflect.deleteProperty(document, "hidden");
  }
});

it("shows a task number once, next to its title", async () => {
  const numbered = { ...campaign, nodes: [{ ...campaign.nodes[0], status: "pending" as const, title: "#7 Review current head", issue_url: "https://github.com/o/r/issues/7" }] };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [numbered], live: {} });
  await render();
  expect(taskOpener("review")?.textContent?.match(/#7/g)).toHaveLength(1);
  expect(taskOpener("review")?.textContent).toContain("Review current head");
});

it("reads the shown campaign in full right after the summary list and notes the details still loading", async () => {
  const summary = { ...campaign, nodes_partial: true, nodes: campaign.nodes.map((node) => ({ ...node, details: "" })) };
  const full = { ...campaign, nodes: campaign.nodes.map((node) => ({ ...node, details: "Stored notes" })) };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [summary], live: {} });
  let finish: (value: Awaited<ReturnType<typeof getCampaignDetail>>) => void = () => {};
  vi.mocked(getCampaignDetail).mockReturnValue(new Promise((resolve) => { finish = resolve; }));
  await render();
  expect(getCampaignDetail).toHaveBeenCalledWith("ongoing");
  await selectTask();
  expect(page()).toContain("Loading details and verification records");
  await act(async () => finish({ campaign: full, live: {} }));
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

it("syncs the active campaign detail sub-tab with view= in the URL while omitting the default overview tab", async () => {
  await render(at("ongoing", "&view=relations"));
  expect(container.querySelector(".campaign-relations")).not.toBeNull();
  expect(window.location.search).toBe("?mode=legacy&campaign=ongoing&view=relations");

  await act(async () => button("Board").click());
  expect(window.location.search).toBe("?mode=legacy&campaign=ongoing&view=board");

  await act(async () => button("Overview").click());
  expect(window.location.search).toBe("?mode=legacy&campaign=ongoing");
});

it("shows one stage flow in the pipeline tab", async () => {
  await render(at("ongoing", "&view=pipeline"));
  expect(container.querySelectorAll(".aui-agent-state-machine")).toHaveLength(1);
  expect(container.querySelector(".aui-agent-metro-map")).toBeNull();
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
    vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [withDone], live: {} });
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
  } finally {
    rectSpy.mockRestore();
    Object.defineProperty(window, "innerWidth", { configurable: true, writable: true, value: originalInnerWidth });
  }
});

it("finds tasks by group name and opens one from the timeline", async () => {
  const multi = {
    ...campaign,
    nodes: [
      makeCampaignNode("g1", { title: "Gateway schema", group: "Gateway", status: "completed" }),
      makeCampaignNode("r1", { title: "Relay worker", group: "Relay", status: "running", dependencies: ["g1"] }),
      makeCampaignNode("r2", { title: "Relay rollout", group: "Relay", status: "pending", dependencies: ["r1"] }),
    ],
  };
  vi.mocked(getCampaigns).mockResolvedValue({ campaigns: [multi], live: {} });
  await render();

  expect(container.querySelector(".campaign-detail-status")?.textContent).toContain("33%");
  await typeValue(container.querySelector<HTMLInputElement>('input[aria-label="Find a task"]')!, "relay");
  expect(rows().sort()).toEqual(["r1", "r2"]);
  await act(async () => taskOpener("r2")!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Relay rollout");
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Close details"]')!.click());

  await act(async () => button("Timeline").click());
  const gantt = container.querySelector(".aui-gantt-timeline-root");
  expect(gantt).not.toBeNull();
  expect(gantt?.getAttribute("data-embedded")).toBe("true");
  expect(gantt?.getAttribute("data-axis")).toBe("wave");
  expect(gantt?.textContent).toContain("Wave 1");
  expect(gantt?.textContent).toContain("Wave 3");

  expect(gantt?.querySelector('.aui-gantt-timeline-lane-summary.is-folded[aria-label="Gateway, 100%"]')).not.toBeNull();
  await act(async () => gantt!.querySelector<HTMLButtonElement>('button.aui-gantt-timeline-bar[data-task-id="r1"]')!.click());
  expect(document.querySelector(".campaign-node-detail h3")?.textContent).toContain("Relay worker");
});
