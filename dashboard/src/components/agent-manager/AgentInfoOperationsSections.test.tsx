// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import type * as api from "../../api";
import type { DetailFold } from "./AgentInfoCardSections";
import { AgentActivitySection } from "./AgentInfoOperationsSections";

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
});
