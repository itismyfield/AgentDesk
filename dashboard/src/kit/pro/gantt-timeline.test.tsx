// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GanttTimeline, type GanttGroup, type GanttTask } from "./gantt-timeline";

const FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  '[tabindex]:not([tabindex="-1"])',
].join(", ");

const TEST_GROUPS: GanttGroup[] = [
  { id: "core", name: "Core" },
  { id: "ops", name: "Ops" },
];

const TEST_TASKS: GanttTask[] = [
  { id: "t1", name: "Schema lock", group: "core", progress: 1, team: "done", subtitle: "#101" },
  { id: "t2", name: "Forum injection", group: "core", progress: 0.5, dependsOn: ["t1"], team: "running", subtitle: "#102" },
  { id: "t3", name: "Release gate", group: "ops", progress: 0, dependsOn: ["t2"], team: "pending", milestone: true, subtitle: "#103" },
];

/**
 * Simulates native browser keyboard activation (Enter or Space) on a focused
 * native <button>. In real browsers, keydown(Enter) and keyup(" ") on a
 * non-disabled <button> dispatch a synthetic click unless keydown called
 * preventDefault(). happy-dom does not synthesize that click automatically, so
 * this helper mirrors the browser activation algorithm while asserting the
 * target is actually a native, focusable <button>.
 */
function pressButtonKey(button: HTMLButtonElement, key: "Enter" | " ") {
  expect(button.tagName).toBe("BUTTON");
  expect(button.type).toBe("button");
  expect(button.disabled).toBe(false);
  expect(document.activeElement).toBe(button);

  const keydown = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true });
  button.dispatchEvent(keydown);
  if (key === "Enter") {
    if (!keydown.defaultPrevented) {
      button.click();
    }
    return;
  }
  const keyup = new KeyboardEvent("keyup", { key, bubbles: true, cancelable: true });
  button.dispatchEvent(keyup);
  if (!keydown.defaultPrevented && !keyup.defaultPrevented) {
    button.click();
  }
}

describe("GanttTimeline native task button accessibility", () => {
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

  describe("list view", () => {
    it("renders a focusable native button in each task row and supports Tab focus, Enter, and Space activation", async () => {
      const onSelectTask = vi.fn();

      await act(async () => {
        root.render(
          <GanttTimeline
            groups={TEST_GROUPS}
            tasks={TEST_TASKS}
            defaultView="list"
            onSelectTask={onSelectTask}
          />,
        );
      });

      const taskButtons = Array.from(
        container.querySelectorAll<HTMLButtonElement>("button.aui-gantt-timeline-list-task-btn"),
      );
      expect(taskButtons).toHaveLength(TEST_TASKS.length);

      // Every task button is in the natural tab order (focusable without tabindex="-1")
      const tabbables = Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
      for (const btn of taskButtons) {
        expect(btn.tagName).toBe("BUTTON");
        expect(btn.getAttribute("type")).toBe("button");
        expect(btn.hasAttribute("data-task-id")).toBe(false);
        expect(tabbables).toContain(btn);
        expect(btn.getAttribute("aria-pressed")).toBe("false");
        expect(btn.hasAttribute("aria-current")).toBe(false);
      }

      // Focus first task button and activate with Enter
      await act(async () => {
        taskButtons[0].focus();
        pressButtonKey(taskButtons[0], "Enter");
      });

      expect(onSelectTask).toHaveBeenCalledTimes(1);
      expect(onSelectTask).toHaveBeenCalledWith("t1");
      expect(taskButtons[0].getAttribute("aria-pressed")).toBe("true");
      expect(taskButtons[0].getAttribute("aria-current")).toBe("true");
      expect(taskButtons[0].closest("tr")?.classList.contains("is-selected")).toBe(true);
      expect(taskButtons[0].closest("tr")?.getAttribute("data-task-id")).toBe("t1");

      // Focus second task button and activate with Space
      await act(async () => {
        taskButtons[1].focus();
        pressButtonKey(taskButtons[1], " ");
      });

      expect(onSelectTask).toHaveBeenCalledTimes(2);
      expect(onSelectTask).toHaveBeenLastCalledWith("t2");
      expect(taskButtons[0].getAttribute("aria-pressed")).toBe("false");
      expect(taskButtons[0].hasAttribute("aria-current")).toBe(false);
      expect(taskButtons[0].closest("tr")?.classList.contains("is-selected")).toBe(false);
      expect(taskButtons[1].getAttribute("aria-pressed")).toBe("true");
      expect(taskButtons[1].getAttribute("aria-current")).toBe("true");
      expect(taskButtons[1].closest("tr")?.classList.contains("is-selected")).toBe(true);
    });

    it("invokes onSelectTask once when clicking the nested task button or a non-button cell, and ignores active text selection", async () => {
      const onSelectTask = vi.fn();

      await act(async () => {
        root.render(
          <GanttTimeline
            groups={TEST_GROUPS}
            tasks={TEST_TASKS}
            defaultView="list"
            onSelectTask={onSelectTask}
          />,
        );
      });

      const firstRow = container.querySelector<HTMLTableRowElement>('tr[data-task-id="t1"]')!;
      const firstBtn = firstRow.querySelector<HTMLButtonElement>("button.aui-gantt-timeline-list-task-btn")!;
      const firstBtnText = firstBtn.querySelector("span")!;
      const secondCell = firstRow.querySelectorAll("td")[1];

      // Clicking inside the nested button must fire onSelectTask exactly once (no double fire from <tr>)
      await act(async () => {
        firstBtnText.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
      });
      expect(onSelectTask).toHaveBeenCalledTimes(1);
      expect(onSelectTask).toHaveBeenLastCalledWith("t1");

      // Clicking a non-button cell on another row preserves pointer convenience
      const secondRow = container.querySelector<HTMLTableRowElement>('tr[data-task-id="t2"]')!;
      const secondRowWaveCell = secondRow.querySelectorAll("td")[1];
      await act(async () => {
        secondRowWaveCell.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
      });
      expect(onSelectTask).toHaveBeenCalledTimes(2);
      expect(onSelectTask).toHaveBeenLastCalledWith("t2");

      // Clicking a row while text is selected must NOT trigger selection
      const getSelectionSpy = vi.spyOn(window, "getSelection").mockReturnValue({
        toString: () => "Schema lock",
      } as Selection);
      try {
        await act(async () => {
          secondCell.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
        });
        expect(onSelectTask).toHaveBeenCalledTimes(2);
      } finally {
        getSelectionSpy.mockRestore();
      }
    });
  });

  describe("timeline view", () => {
    it("renders sticky task cells as native buttons without data-task-id and supports Tab focus, Enter, Space, and click", async () => {
      const onSelectTask = vi.fn();

      await act(async () => {
        root.render(
          <GanttTimeline
            groups={TEST_GROUPS}
            tasks={TEST_TASKS}
            defaultView="timeline"
            onSelectTask={onSelectTask}
          />,
        );
      });

      // Ensure no clickable div remains for sticky task cells
      expect(container.querySelector("div.aui-gantt-timeline-task-cell")).toBeNull();

      const stickyButtons = Array.from(
        container.querySelectorAll<HTMLButtonElement>("button.aui-gantt-timeline-task-cell"),
      );
      expect(stickyButtons).toHaveLength(TEST_TASKS.length);

      const tabbables = Array.from(container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
      for (const btn of stickyButtons) {
        expect(btn.tagName).toBe("BUTTON");
        expect(btn.getAttribute("type")).toBe("button");
        // Omit data-task-id so CampaignRelations critical-path rules only ring timeline bar buttons
        expect(btn.hasAttribute("data-task-id")).toBe(false);
        expect(tabbables).toContain(btn);
        expect(btn.getAttribute("aria-pressed")).toBe("false");
        expect(btn.hasAttribute("aria-current")).toBe(false);
      }

      // Timeline bar and milestone buttons still carry data-task-id
      const barButtons = Array.from(
        container.querySelectorAll<HTMLButtonElement>("button[data-task-id]"),
      );
      expect(barButtons.map((b) => b.getAttribute("data-task-id"))).toEqual(["t1", "t2", "t3"]);

      // Activate first sticky task cell with Enter
      await act(async () => {
        stickyButtons[0].focus();
        pressButtonKey(stickyButtons[0], "Enter");
      });
      expect(onSelectTask).toHaveBeenCalledTimes(1);
      expect(onSelectTask).toHaveBeenLastCalledWith("t1");
      expect(stickyButtons[0].getAttribute("aria-pressed")).toBe("true");
      expect(stickyButtons[0].getAttribute("aria-current")).toBe("true");
      expect(stickyButtons[0].classList.contains("is-selected")).toBe(true);

      // Activate second sticky task cell with Space
      await act(async () => {
        stickyButtons[1].focus();
        pressButtonKey(stickyButtons[1], " ");
      });
      expect(onSelectTask).toHaveBeenCalledTimes(2);
      expect(onSelectTask).toHaveBeenLastCalledWith("t2");
      expect(stickyButtons[0].getAttribute("aria-pressed")).toBe("false");
      expect(stickyButtons[0].hasAttribute("aria-current")).toBe(false);
      expect(stickyButtons[1].getAttribute("aria-pressed")).toBe("true");
      expect(stickyButtons[1].getAttribute("aria-current")).toBe("true");
      expect(stickyButtons[1].classList.contains("is-selected")).toBe(true);

      // Activate third sticky task cell via click
      await act(async () => {
        stickyButtons[2].click();
      });
      expect(onSelectTask).toHaveBeenCalledTimes(3);
      expect(onSelectTask).toHaveBeenLastCalledWith("t3");
      expect(stickyButtons[2].getAttribute("aria-pressed")).toBe("true");
      expect(stickyButtons[2].getAttribute("aria-current")).toBe("true");
    });

    it("preserves roving tabindex ArrowDown/ArrowUp navigation on timeline bar buttons", async () => {
      const onSelectTask = vi.fn();

      await act(async () => {
        root.render(
          <GanttTimeline
            groups={TEST_GROUPS}
            tasks={TEST_TASKS}
            defaultView="timeline"
            onSelectTask={onSelectTask}
          />,
        );
      });

      const barButtons = Array.from(
        container.querySelectorAll<HTMLButtonElement>("button[data-task-id]"),
      );
      expect(barButtons[0].getAttribute("tabindex")).toBe("0");
      expect(barButtons[1].getAttribute("tabindex")).toBe("-1");
      expect(barButtons[2].getAttribute("tabindex")).toBe("-1");

      await act(async () => {
        barButtons[0].focus();
        barButtons[0].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
      });
      expect(document.activeElement).toBe(barButtons[1]);
      expect(barButtons[1].getAttribute("tabindex")).toBe("0");

      await act(async () => {
        barButtons[1].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true, cancelable: true }));
      });
      expect(document.activeElement).toBe(barButtons[0]);
      expect(barButtons[0].getAttribute("tabindex")).toBe("0");
    });
  });

  describe("focus-visible and touch-target styles", () => {
    it("declares inset focus ring on sticky cells, focus ring on list task buttons, and 44px coarse-pointer target", async () => {
      await act(async () => {
        root.render(<GanttTimeline groups={TEST_GROUPS} tasks={TEST_TASKS} defaultView="list" />);
      });

      const styleText = container.querySelector("style")?.textContent ?? "";
      expect(styleText).toContain(".aui-gantt-timeline-task-cell:focus-visible { outline:2px solid var(--gt-fg); outline-offset:-2px; }");
      expect(styleText).toContain(".aui-gantt-timeline-list-task-btn:focus-visible");
      expect(styleText).toContain(".aui-gantt-timeline-table tr.is-selected td");
      const coarseLine = styleText
        .split("\n")
        .find((line) => line.startsWith("@media (pointer: coarse), (max-width: 899px)"));
      expect(coarseLine).toContain(".aui-gantt-timeline-list-task-btn { min-height:44px; }");
    });
  });
});
