// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type * as api from "../../api";
import type { DetailFold } from "./AgentInfoCardSections";
import { AgentActivitySection, AgentTelemetrySection } from "./AgentInfoOperationsSections";

const enTr = (_ko: string, en: string) => en;
const openFold: DetailFold = { foldable: false, open: true, onToggle: () => {} };

const ROUTING: api.TimelineEvent = {
  id: "e1",
  source: "dispatch",
  type: "routing",
  title: "PR review run",
  status: "selected",
  timestamp: Date.parse("2026-12-01T01:00:00Z"),
  duration_ms: 42_000,
};

describe("AgentInfoOperationsSections activity", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it("shows routing criteria separately from session execution metrics", async () => {
    const decision_trace = {
      policy_name: "intake_routing", hit_policy: "first_match", matched_rule_ids: ["preferred_label_match"],
      inputs: { target_instance_id: "worker-label", requirements_checked: false, eligible_candidates: 3 },
    };
    const routing: api.TimelineEvent = { ...ROUTING, decision_trace };
    await act(async () => root.render(<AgentActivitySection tr={enTr} isKo={false} fold={openFold} timeline={[routing]} audit={[]} />));
    for (const value of ["intake_routing", "first_match", "preferred_label_match", "Target node: worker-label", "Eligible candidates: 3"]) expect(container.textContent).toContain(value);
    expect(container.querySelector('[data-testid^="agent-timeline-"]')).toBeNull();

    const owner: api.TimelineEvent = {
      ...routing,
      decision_trace: { ...decision_trace, matched_rule_ids: ["live_session_owner"], inputs: { target_instance_id: "worker-owner", requirements_checked: false } },
    };
    await act(async () => root.render(<AgentActivitySection tr={enTr} isKo={false} fold={openFold} timeline={[owner]} audit={[]} />));
    expect(container.textContent).toContain("live_session_owner");
    expect(container.textContent).toContain("Target node: worker-owner");
    expect(container.textContent).not.toContain("Eligible candidates");
    expect(container.textContent).not.toContain("preferred_label_match");
  });

  it("reads the three telemetry APIs only when opened and keeps the rest when one fails", async () => {
    const stamps = { window: "24h", window_start: "2026-12-24T01:00:00Z", window_end: "2026-12-25T01:00:00Z", as_of: "2026-12-25T01:10:00Z", timezone: "Asia/Seoul", agent_id: "agent a" };
    const split: api.AgentTimeSplitResponse = {
      ...stamps, source: "turns", window_ms: 86_400_000, working_ms: 7_200_000, waiting_human_ms: 3_600_000, idle_ms: 10_800_000, unknown_ms: 64_800_000,
      tool_calls_ms: 14_400_000, tool_calls_count: 9, coverage: { turns_count: 3, tool_timed_count: 4, tool_untimed_count: 5, decisions_count: 1 },
    };
    const range: api.LatencyRangeResponse = {
      ...stamps, scope: "turn", source: "turns.duration_ms", bucket_ms: 3_600_000, target_ms: 60_000,
      buckets: [
        { bucket_start: "2026-12-24T01:00:00Z", count: 2, p50_ms: 42_000, p95_ms: null, max_ms: null },
        { bucket_start: "2026-12-24T02:00:00Z", count: 0, p50_ms: null, p95_ms: null, max_ms: null },
      ],
    };
    const paths = {
      split: "/api/agents/agent%20a/time-split?window=24h",
      latency: "/api/telemetry/latency-range?window=24h&agent_id=agent%20a",
      tools: "/api/agents/agent%20a/tool-activity?days=14&kind=tool",
    };
    const requested: string[] = [];
    vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL) => {
      const path = String(input);
      requested.push(path);
      const body = path === paths.split ? split : path === paths.latency ? range : null;
      return new Response(JSON.stringify(body ?? { error: "missing" }), { status: body ? 200 : 404, headers: { "content-type": "application/json" } });
    }));
    const render = (open: boolean) => act(async () => root.render(<AgentTelemetrySection agentId="agent a" tr={enTr} isKo={false} fold={{ foldable: true, open, onToggle: () => {} }} />));

    await render(false);
    expect(requested).toEqual([]);

    await render(true);
    await vi.waitFor(() => act(async () => expect(container.textContent).toContain("Could not load tool calls")));
    expect([...requested].sort()).toEqual(Object.values(paths).sort());
    for (const value of ["Working2h8%", "Not recorded18h75%", "Tool time 4h", "4/9 calls timed"]) expect(container.textContent).toContain(value);
    const rows = Array.from(container.querySelectorAll("tbody tr"), (row) => Array.from(row.querySelectorAll("td"), (cell) => cell.textContent));
    expect(rows).toEqual([["42s", "Not recorded", "2"]]);

    const retry = Array.from(container.querySelectorAll("button")).filter((button) => button.textContent === "Retry");
    expect(retry).toHaveLength(1);
    await act(async () => retry[0].click());
    expect(requested.slice(3)).toEqual([paths.tools]);
  });
});
