// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { InlineDiff } from "./inline-diff";

function createMobileMatchMedia() {
  return vi.fn((query: string) => ({
    matches: query.includes("max-width:899px") || query.includes("max-width: 899px"),
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(() => true),
  }));
}

describe("InlineDiff mobile dialog sheet accessibility", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("matchMedia", createMobileMatchMedia());
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      cb(0);
      return 1;
    });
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

  function mockVisibleLayout(sheet: HTMLElement, proposal: HTMLElement) {
    Object.defineProperty(proposal, "getClientRects", {
      configurable: true,
      value: () => [{ top: 20, bottom: 40, left: 10, right: 80, width: 70, height: 20 }],
    });
    const sheetButtons = sheet.querySelectorAll<HTMLButtonElement>("button");
    for (const btn of sheetButtons) {
      Object.defineProperty(btn, "offsetParent", {
        configurable: true,
        get: () => sheet,
      });
    }
  }

  it("renders role=dialog with aria-modal=true, backdrop, traps Tab/Shift+Tab, and restores focus on Escape", async () => {
    await act(async () => {
      root.render(
        <InlineDiff
          original="Keep the old prompt wording here."
          suggested="Keep the updated prompt wording here."
        />,
      );
    });

    const proposal = container.querySelector<HTMLElement>('.aui-inline-diff-proposal[data-change-index="0"]');
    expect(proposal).not.toBeNull();

    // Open mobile sheet by focusing and clicking the proposal
    await act(async () => {
      proposal!.focus();
      proposal!.click();
    });

    const dialog = document.body.querySelector<HTMLDivElement>('.aui-inline-diff-sheet[role="dialog"]');
    const backdrop = document.body.querySelector<HTMLDivElement>(".aui-inline-diff-backdrop");
    expect(dialog).not.toBeNull();
    expect(backdrop).not.toBeNull();
    expect(dialog?.getAttribute("aria-modal")).toBe("true");
    expect(backdrop?.getAttribute("aria-hidden")).toBe("true");

    mockVisibleLayout(dialog!, proposal!);

    const sheetButtons = Array.from(dialog!.querySelectorAll<HTMLButtonElement>("button"));
    expect(sheetButtons.length).toBeGreaterThanOrEqual(5);
    const firstBtn = sheetButtons[0];
    const lastBtn = sheetButtons[sheetButtons.length - 1];

    // Focus should have moved inside the dialog on open
    expect(dialog!.contains(document.activeElement)).toBe(true);

    // Tab from last button wraps to first button
    lastBtn.focus();
    expect(document.activeElement).toBe(lastBtn);
    const tabForward = new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true });
    await act(async () => {
      lastBtn.dispatchEvent(tabForward);
    });
    expect(tabForward.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(firstBtn);

    // Shift+Tab from first button wraps to last button
    const tabBackward = new KeyboardEvent("keydown", {
      key: "Tab",
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    });
    await act(async () => {
      firstBtn.dispatchEvent(tabBackward);
    });
    expect(tabBackward.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(lastBtn);

    // Escape closes the sheet and restores focus to the triggering proposal without reopening
    await act(async () => {
      dialog!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    });
    expect(document.body.querySelector('.aui-inline-diff-sheet[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(proposal);
  });

  it("closes the mobile sheet when the backdrop is clicked and restores focus to the proposal", async () => {
    await act(async () => {
      root.render(
        <InlineDiff
          original="Alpha beta gamma"
          suggested="Alpha delta gamma"
        />,
      );
    });

    const proposal = container.querySelector<HTMLElement>('.aui-inline-diff-proposal[data-change-index="0"]');
    expect(proposal).not.toBeNull();

    await act(async () => {
      proposal!.focus();
      proposal!.click();
    });

    const dialog = document.body.querySelector<HTMLDivElement>('.aui-inline-diff-sheet[role="dialog"]');
    const backdrop = document.body.querySelector<HTMLDivElement>(".aui-inline-diff-backdrop");
    expect(dialog).not.toBeNull();
    expect(backdrop).not.toBeNull();
    mockVisibleLayout(dialog!, proposal!);

    await act(async () => {
      backdrop!.click();
    });

    expect(document.body.querySelector('.aui-inline-diff-sheet[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(proposal);
  });
});
