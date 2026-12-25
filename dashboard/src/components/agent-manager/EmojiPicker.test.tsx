// @vitest-environment happy-dom

import React, { act, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AgentOverlay } from "./AgentOverlay";
import EmojiPicker from "./EmojiPicker";

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean })
  .IS_REACT_ACT_ENVIRONMENT = true;

vi.mock("../../i18n", () => ({
  useI18n: () => ({
    t: (input: { en?: string; ko?: string } | string) => {
      if (typeof input === "string") return input;
      return input.en || input.ko || "";
    },
  }),
}));

vi.mock("./EmojiPickerLibraryPanel", () => ({
  default: ({ onSelect }: { onSelect: (emoji: string) => void }) => (
    <div>
      <input type="text" aria-label="Search emoji" />
      <button type="button" onClick={() => onSelect("🚀")}>
        🚀
      </button>
      <button type="button" onClick={() => onSelect("🔥")}>
        🔥
      </button>
    </div>
  ),
}));

describe("EmojiPicker", () => {
  let container: HTMLDivElement | null = null;
  let root: Root | null = null;

  async function render(element: ReactNode) {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root?.render(element);
    });
    return container;
  }

  async function waitForReturnFocus() {
    await act(async () => {
      await new Promise((resolve) => window.setTimeout(resolve, 0));
    });
  }

  async function openPicker(button: HTMLButtonElement) {
    button.focus();
    await act(async () => {
      button.click();
    });
    // Flush lazy component Suspense resolution
    await act(async () => {
      await new Promise((resolve) => window.setTimeout(resolve, 0));
    });
  }

  afterEach(async () => {
    if (root) {
      await act(async () => {
        root?.unmount();
      });
      root = null;
    }
    container?.remove();
    container = null;
    document.body.removeAttribute("style");
    vi.clearAllMocks();
  });

  it("renders with aria-expanded and aria-label", async () => {
    const target = await render(<EmojiPicker value="🤖" onChange={() => {}} />);
    const button = target.querySelector("button");
    expect(button).not.toBeNull();
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    expect(button?.getAttribute("aria-label")).toBe("Selected icon: 🤖, change icon");
    expect(button?.getAttribute("aria-haspopup")).toBe("dialog");
  });

  it("passes id prop to the button", async () => {
    const target = await render(<EmojiPicker id="test-emoji-picker" value="🤖" onChange={() => {}} />);
    const button = target.querySelector("button");
    expect(button).not.toBeNull();
    expect(button?.getAttribute("id")).toBe("test-emoji-picker");
  });

  it("renders the portaled modal dialog with aria-modal and translated accessible name", async () => {
    const target = await render(<EmojiPicker value="🤖" onChange={() => {}} />);
    const button = target.querySelector("button") as HTMLButtonElement;

    await openPicker(button);

    const dialog = document.querySelector('[role="dialog"]');
    expect(dialog).not.toBeNull();
    expect(dialog?.getAttribute("aria-modal")).toBe("true");
    expect(dialog?.getAttribute("aria-label")).toBe("Choose an icon");
    expect(button.getAttribute("aria-expanded")).toBe("true");
  });

  it("moves initial focus into the dialog and traps Tab navigation inside", async () => {
    const target = await render(
      <div>
        <button type="button">Outside before</button>
        <EmojiPicker value="🤖" onChange={() => {}} />
        <button type="button">Outside after</button>
      </div>,
    );
    const trigger = target.querySelector('button[aria-haspopup="dialog"]') as HTMLButtonElement;

    await openPicker(trigger);

    const dialog = document.querySelector('[role="dialog"]') as HTMLElement;
    expect(dialog).not.toBeNull();
    expect(dialog.contains(document.activeElement)).toBe(true);

    const focusables = Array.from(
      dialog.querySelectorAll<HTMLElement>("input, button"),
    );
    expect(focusables.length).toBeGreaterThanOrEqual(2);

    const first = focusables[0];
    const last = focusables[focusables.length - 1];

    // Forward Tab from last focusable wraps to first inside dialog
    last.focus();
    await act(async () => {
      last.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Tab", bubbles: true, cancelable: true }),
      );
    });
    expect(dialog.contains(document.activeElement)).toBe(true);
    expect(document.activeElement).toBe(first);

    // Shift+Tab from first focusable wraps to last inside dialog
    first.focus();
    await act(async () => {
      first.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Tab",
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(dialog.contains(document.activeElement)).toBe(true);
    expect(document.activeElement).toBe(last);
  });

  it("closes on Escape and restores focus to the trigger", async () => {
    const target = await render(<EmojiPicker value="🤖" onChange={() => {}} />);
    const button = target.querySelector("button") as HTMLButtonElement;

    await openPicker(button);
    expect(document.querySelector('[role="dialog"]')).not.toBeNull();

    await act(async () => {
      document.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
    });
    await waitForReturnFocus();

    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(button.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(button);
  });

  it("returns focus to the trigger when dismissed by an outside click", async () => {
    const target = await render(<EmojiPicker value="🤖" onChange={() => {}} />);
    const button = target.querySelector("button") as HTMLButtonElement;
    const outside = document.createElement("div");
    document.body.appendChild(outside);

    await openPicker(button);
    expect(document.querySelector('[role="dialog"]')).not.toBeNull();

    await act(async () => {
      outside.dispatchEvent(
        new PointerEvent("pointerdown", { bubbles: true, cancelable: true }),
      );
    });
    await waitForReturnFocus();

    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(button);

    outside.remove();
  });

  it("selects an emoji, closes the dialog, and restores focus to the trigger", async () => {
    const onChange = vi.fn();
    const target = await render(<EmojiPicker value="🤖" onChange={onChange} />);
    const button = target.querySelector("button") as HTMLButtonElement;

    await openPicker(button);
    const dialog = document.querySelector('[role="dialog"]') as HTMLElement;
    const rocketButton = Array.from(dialog.querySelectorAll("button")).find(
      (btn) => btn.textContent === "🚀",
    ) as HTMLButtonElement;
    expect(rocketButton).not.toBeNull();

    await act(async () => {
      rocketButton.click();
    });
    await waitForReturnFocus();

    expect(onChange).toHaveBeenCalledWith("🚀");
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(document.activeElement).toBe(button);
  });

  it("intercepts Escape inside AgentOverlay without closing AgentOverlay", async () => {
    const onOverlayClose = vi.fn();
    await render(
      <AgentOverlay
        variant="sheet"
        ariaLabel="Agent form"
        onClose={onOverlayClose}
        header={<h2>Edit agent</h2>}
      >
        <EmojiPicker value="🤖" onChange={() => {}} />
      </AgentOverlay>,
    );

    const trigger = document.querySelector('button[aria-haspopup="dialog"]') as HTMLButtonElement;
    expect(trigger).not.toBeNull();

    await openPicker(trigger);
    const dialogs = document.querySelectorAll('[role="dialog"]');
    expect(dialogs.length).toBe(2);

    const emojiDialog = document.querySelector('[role="dialog"][aria-label="Choose an icon"]') as HTMLElement;
    expect(emojiDialog).not.toBeNull();

    const active = (document.activeElement as HTMLElement | null) ?? emojiDialog;
    await act(async () => {
      active.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
    });
    await waitForReturnFocus();

    expect(document.querySelector('[role="dialog"][aria-label="Choose an icon"]')).toBeNull();
    expect(onOverlayClose).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(trigger);
  });
});
