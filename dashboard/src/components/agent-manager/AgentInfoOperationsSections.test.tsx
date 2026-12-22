// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type * as api from "../../api";
import type { DetailFold } from "./AgentInfoCardSections";
import {
  AgentActivitySection,
  buildTimelineLatencyPoints,
  buildTimelineTimeSlices,
} from "./AgentInfoOperationsSections";

const koTr = (ko: string, _en: string) => ko;
const enTr = (_ko: string, en: string) => en;
const openFold: DetailFold = { foldable: false, open: true, onToggle: () => {} };

const BASE_TS = Date.parse("2026-12-01T01:00:00Z"); // 10:00 KST

const EVENTS: api.TimelineEvent[] = [
  {
    id: "e1",
    source: "session",
    type: "session",
    title: "PR review run",
    status: "completed",
    timestamp: BASE_TS,
    duration_ms: 42_000,
  },
  {
    id: "e2",
    source: "session",
    type: "session",
    title: "Audit sync",
    status: "completed",
    timestamp: BASE_TS + 15 * 60_000,
    duration_ms: 88_000,
  },
  {
    id: "e3",
    source: "session",
    type: "session",
    title: "Unit test gate",
    status: "completed",
    timestamp: BASE_TS + 2 * 3_600_000,
    duration_ms: 25_000,
  },
];

describe("AgentInfoOperationsSections timeline analytics", () => {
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
  });

  it("shows routing criteria separately from session execution metrics", async () => {
    const decision_trace = {
      policy_name: "intake_routing", hit_policy: "first_match", matched_rule_ids: ["preferred_label_match"],
      inputs: { target_instance_id: "worker-label", requirements_checked: false, eligible_candidates: 3 },
    };
    const routing: api.TimelineEvent = { ...EVENTS[0], source: "dispatch", type: "routing", status: "selected", decision_trace };
    await act(async () => root.render(<AgentActivitySection tr={enTr} isKo={false} fold={openFold} timeline={[routing]} audit={[]} />));
    for (const value of ["intake_routing", "first_match", "preferred_label_match", "Target node: worker-label", "Eligible candidates: 3"]) expect(container.textContent).toContain(value);
    expect(buildTimelineTimeSlices([routing], enTr)).toEqual([]);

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

  it("aggregates cumulative duration by source and buckets p50/p95 across time windows", () => {
    const slices = buildTimelineTimeSlices(EVENTS, enTr);
    expect(slices).toEqual([
      { id: "session", label: "Session", ms: 155_000 },
    ]);

    const points = buildTimelineLatencyPoints(EVENTS);
    expect(points).toHaveLength(2);
    expect(points[0].label).toBe("10:00");
    expect(points[0].runs).toBe(2);
    expect(points[0].p50).toBeLessThanOrEqual(points[0].p95);
    expect(points[1].label).toBe("12:00");
    expect(points[1].runs).toBe(1);
  });

  it("renders AgentTimeSplit and LatencyRange with ko/en labels without Korean leaks in English", async () => {
    await act(async () => {
      root.render(
        <AgentActivitySection
          tr={koTr}
          isKo
          fold={openFold}
          timeline={EVENTS}
          audit={[]}
        />,
      );
    });

    const split = container.querySelector<HTMLElement>('[data-testid="agent-timeline-time-split"]');
    const latency = container.querySelector<HTMLElement>('[data-testid="agent-timeline-latency-range"]');
    expect(split).not.toBeNull();
    expect(latency).not.toBeNull();
    expect(split!.textContent).toContain("소스별 누적 소요시간");
    expect(latency!.textContent).toContain("최근 타임라인 소요시간 p50–p95");
    expect(latency!.textContent).toContain("기준 초과");

    await act(async () => {
      root.render(
        <AgentActivitySection
          tr={enTr}
          isKo={false}
          fold={openFold}
          timeline={EVENTS}
          audit={[]}
        />,
      );
    });

    const enMetrics = container.querySelector<HTMLElement>('[data-testid="agent-timeline-metrics"]')!;
    expect(enMetrics.textContent).toContain("Cumulative duration by source");
    expect(enMetrics.textContent).toContain("Recent timeline duration p50–p95");
    expect(enMetrics.textContent).not.toMatch(/[가-힣]/);
  });

  it("cleanly omits LatencyRange when <2 buckets exist, and omits both when duration_ms is missing", async () => {
    await act(async () => {
      root.render(
        <AgentActivitySection
          tr={koTr}
          isKo
          fold={openFold}
          timeline={[EVENTS[0]]}
          audit={[]}
        />,
      );
    });
    expect(container.querySelector('[data-testid="agent-timeline-time-split"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="agent-timeline-latency-range"]')).toBeNull();

    await act(async () => {
      root.render(
        <AgentActivitySection
          tr={koTr}
          isKo
          fold={openFold}
          timeline={[{ ...EVENTS[0], duration_ms: null }]}
          audit={[]}
        />,
      );
    });
    expect(container.querySelector('[data-testid="agent-timeline-metrics"]')).toBeNull();
  });
});
