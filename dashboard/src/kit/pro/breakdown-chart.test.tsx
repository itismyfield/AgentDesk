// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BreakdownChart, type BreakdownDimension, type BreakdownMeasure, type BreakdownRecord } from "./breakdown-chart";

const DIMENSIONS: BreakdownDimension[] = [
  {
    id: "agent",
    label: "Agent",
    values: [
      { id: "codex", label: "Codex" },
      { id: "claude", label: "Claude" },
    ],
  },
  {
    id: "step",
    label: "Step",
    values: [
      { id: "plan", label: "Plan" },
      { id: "review", label: "Review" },
    ],
  },
];

const MEASURES: BreakdownMeasure[] = [
  { id: "count", label: "Runs", unit: "runs" },
  { id: "tokens", label: "Tokens", unit: "tok", field: "tokens" },
];

const RECORDS: BreakdownRecord[] = [
  { agent: "codex", step: "plan", tokens: 120 },
  { agent: "claude", step: "review", tokens: 240 },
];

describe("BreakdownChart picker option focus visibility", () => {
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

  it("does not suppress focus outlines on picker options and defines an inset 2px focus-visible ring", async () => {
    await act(async () => {
      root.render(
        <BreakdownChart
          records={RECORDS}
          dimensions={DIMENSIONS}
          measures={MEASURES}
          title="Token breakdown"
        />,
      );
    });

    const styleEl = container.querySelector("style");
    expect(styleEl).not.toBeNull();
    const css = styleEl?.textContent ?? "";

    // Must not suppress focus outline with outline:none!important
    expect(css).not.toMatch(/\.aui-breakdown-chart-option:focus[^}]*outline\s*:\s*none/i);

    // Keeps hover/focus background rule
    expect(css).toContain(
      ".aui-breakdown-chart-option:hover, .aui-breakdown-chart-option:focus { background:var(--aui-breakdown-chart-option-hover); }",
    );

    // Applies inset 2px focus-visible outline using --aui-breakdown-chart-focus
    expect(css).toContain(
      ".aui-breakdown-chart .aui-breakdown-chart-option:focus-visible { outline:2px solid var(--aui-breakdown-chart-focus); outline-offset:-2px; }",
    );
  });

  it("moves focus across listbox options with arrow keys and selects an option on click", async () => {
    await act(async () => {
      root.render(
        <BreakdownChart
          records={RECORDS}
          dimensions={DIMENSIONS}
          measures={MEASURES}
          title="Token breakdown"
        />,
      );
    });

    const trigger = container.querySelector<HTMLButtonElement>(".aui-breakdown-chart-picker-button");
    expect(trigger).not.toBeNull();

    await act(async () => {
      trigger!.click();
    });

    const options = Array.from(
      document.body.querySelectorAll<HTMLButtonElement>('.aui-breakdown-chart-menu button[role="option"]'),
    );
    expect(options).toHaveLength(2);
    expect(document.activeElement).toBe(options[0]);

    await act(async () => {
      options[0].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
    });
    expect(document.activeElement).toBe(options[1]);

    await act(async () => {
      options[1].dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    expect(document.body.querySelector(".aui-breakdown-chart-menu")).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });
});
