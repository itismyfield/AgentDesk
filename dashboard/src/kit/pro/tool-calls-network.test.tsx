// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ToolCallsNetwork, type NetworkAgent, type NetworkCall } from "./tool-calls-network";

const AGENTS: NetworkAgent[] = [
  { id: "codex", name: "Codex" },
  { id: "claude", name: "Claude" },
];

const CALLS: NetworkCall[] = [
  {
    id: "c1",
    name: "read_file",
    kind: "tool",
    status: "done",
    agent: "codex",
    start: 100,
    end: 320,
    bytes: 2048,
  },
  {
    id: "c2",
    name: "apply_patch",
    kind: "tool",
    status: "failed",
    agent: "claude",
    start: 400,
    end: 550,
    bytes: 512,
    error: "patch conflict",
  },
];

describe("ToolCallsNetwork columnheader and button role separation", () => {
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

  it("wraps each sortable native button inside a div[role=columnheader] with aria-sort and preserves responsive classes", async () => {
    await act(async () => {
      root.render(<ToolCallsNetwork calls={CALLS} agents={AGENTS} title="Tool calls" />);
    });

    const headerRow = container.querySelector<HTMLDivElement>('.aui-tool-calls-network-cols[role="row"]');
    expect(headerRow).not.toBeNull();

    const columnHeaders = Array.from(headerRow!.querySelectorAll<HTMLElement>('[role="columnheader"]'));
    expect(columnHeaders).toHaveLength(5);

    // Every role="columnheader" is a <div>, never a <button>
    for (const header of columnHeaders) {
      expect(header.tagName).toBe("DIV");
    }

    // Static agent column stays index 1 with aui-tool-calls-network-col-agent
    expect(columnHeaders[1].classList.contains("aui-tool-calls-network-col-agent")).toBe(true);
    expect(columnHeaders[1].querySelector("button")).toBeNull();

    // Responsive size visibility class lives on the outer columnheader div
    expect(columnHeaders[3].classList.contains("aui-tool-calls-network-col-size")).toBe(true);

    // Four sortable headers each contain a native <button type="button"> without a role override
    const sortableHeaders = [columnHeaders[0], columnHeaders[2], columnHeaders[3], columnHeaders[4]];
    const sortableButtons = sortableHeaders.map((header) => header.querySelector<HTMLButtonElement>("button"));

    for (let i = 0; i < sortableHeaders.length; i++) {
      const header = sortableHeaders[i];
      const btn = sortableButtons[i];
      expect(btn).not.toBeNull();
      expect(btn!.tagName).toBe("BUTTON");
      expect(btn!.getAttribute("type")).toBe("button");
      expect(btn!.hasAttribute("role")).toBe(false);
      expect(btn!.hasAttribute("aria-sort")).toBe(false);
      expect(btn!.classList.contains("aui-tool-calls-network-col-btn")).toBe(true);
      expect(btn!.classList.contains("aui-tool-calls-network-col-size")).toBe(false);
      expect(header.getAttribute("aria-sort")).toBe("none");
    }

    // Clicking the Name sort button updates aria-sort on its parent columnheader
    await act(async () => {
      sortableButtons[0]!.click();
    });
    expect(sortableHeaders[0].getAttribute("aria-sort")).toBe("ascending");
    expect(sortableHeaders[1].getAttribute("aria-sort")).toBe("none");

    // Clicking again toggles to descending
    await act(async () => {
      sortableButtons[0]!.click();
    });
    expect(sortableHeaders[0].getAttribute("aria-sort")).toBe("descending");
  });
});
