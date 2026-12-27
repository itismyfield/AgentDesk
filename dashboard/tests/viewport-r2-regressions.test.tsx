// @vitest-environment happy-dom

import { act, useState, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { AppTopBar } from "../src/app/AppTopBar";
import { PRIMARY_ROUTES } from "../src/app/routes";
import { ActionMenu } from "../src/components/common/ActionMenu";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  if (!Element.prototype.scrollIntoView) {
    Element.prototype.scrollIntoView = () => {};
  }
  const dialog = HTMLDialogElement.prototype as HTMLDialogElement & {
    showModal?: () => void;
    show?: () => void;
    close?: () => void;
    showPopover?: () => void;
    hidePopover?: () => void;
  };
  if (typeof dialog.showModal !== "function") {
    dialog.showModal = function showModal(this: HTMLDialogElement) {
      this.setAttribute("open", "");
    };
  }
  if (typeof dialog.show !== "function") {
    dialog.show = function show(this: HTMLDialogElement) {
      this.setAttribute("open", "");
    };
  }
  if (typeof dialog.close !== "function") {
    dialog.close = function close(this: HTMLDialogElement) {
      this.removeAttribute("open");
    };
  }
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
  document.body.removeAttribute("style");
  vi.restoreAllMocks();
});

async function render(ui: ReactNode) {
  await act(async () => {
    root.render(ui);
  });
}

describe("Round 2B viewport, overlay, focus & light theme regressions", () => {
  it("moves focus into AppTopBar notification dialog on open, traps Tab/Shift+Tab, renders mobile backdrop, and restores Bell focus on close", async () => {
    function TopBarHarness() {
      const [showNotificationPanel, setShowNotificationPanel] = useState(false);
      return (
        <MemoryRouter initialEntries={["/home"]}>
          <AppTopBar
            currentRoute={PRIMARY_ROUTES[0]}
            wsConnected={true}
            dismissNotification={() => {}}
            isKo={true}
            isMobileViewport={false}
            headerZIndex={20}
            notificationBadgeCount={1}
            popoverZIndex={40}
            recentNotifications={[
              {
                id: "notif-1",
                message: "빌드 완료",
                type: "success",
                ts: Date.now() - 5_000,
              },
            ]}
            resolvedTheme="light"
            runningTasks={[]}
            setShowCommandPalette={() => {}}
            setShowNotificationPanel={setShowNotificationPanel}
            setShowTweaksPanel={() => {}}
            showNotificationPanel={showNotificationPanel}
            toggleShellTheme={() => {}}
          />
        </MemoryRouter>
      );
    }

    await render(<TopBarHarness />);

    const bellButton = container.querySelector<HTMLButtonElement>('button[aria-label="알림 1개"]')!;
    const themeButton = container.querySelector<HTMLButtonElement>('button[aria-label="어두운 화면으로 전환"]')!;
    const appearanceButton = container.querySelector<HTMLButtonElement>('button[aria-label="화면 꾸미기"]')!;

    expect(bellButton.className).toContain("pointer-coarse:[--size:44px]!");
    expect(themeButton.className).toContain("pointer-coarse:[--size:44px]!");
    expect(appearanceButton.className).toContain("pointer-coarse:[--size:44px]!");

    bellButton.focus();
    await act(async () => {
      bellButton.click();
    });

    const dialog = container.querySelector<HTMLElement>('[role="dialog"][aria-label="알림"]');
    expect(dialog).not.toBeNull();
    const backdrop = container.querySelector<HTMLElement>('div[aria-hidden="true"].fixed.inset-0');
    expect(backdrop).not.toBeNull();
    expect(backdrop?.style.zIndex).toBe("39");

    const closeButton = dialog!.querySelector<HTMLButtonElement>('button[aria-label="알림 창 닫기"]')!;
    const dismissButton = dialog!.querySelector<HTMLButtonElement>('button[aria-label="알림 지우기"]')!;
    expect(document.activeElement).toBe(closeButton);

    // Shift+Tab on first focusable wraps to last focusable
    let shiftTabPrevented = false;
    await act(async () => {
      const event = new KeyboardEvent("keydown", {
        key: "Tab",
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      });
      closeButton.dispatchEvent(event);
      shiftTabPrevented = event.defaultPrevented;
    });
    expect(shiftTabPrevented).toBe(true);
    expect(document.activeElement).toBe(dismissButton);

    // Tab on last focusable wraps to first focusable
    let tabPrevented = false;
    await act(async () => {
      const event = new KeyboardEvent("keydown", {
        key: "Tab",
        shiftKey: false,
        bubbles: true,
        cancelable: true,
      });
      dismissButton.dispatchEvent(event);
      tabPrevented = event.defaultPrevented;
    });
    expect(tabPrevented).toBe(true);
    expect(document.activeElement).toBe(closeButton);

    // Escape closes dialog and restores focus to Bell trigger
    await act(async () => {
      document.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(container.querySelector('[role="dialog"][aria-label="알림"]')).toBeNull();
    expect(document.activeElement).toBe(bellButton);

    // Reopen and close via × close button -> restores focus to Bell trigger
    await act(async () => {
      bellButton.click();
    });
    const reopenedClose = container.querySelector<HTMLButtonElement>('button[aria-label="알림 창 닫기"]')!;
    expect(document.activeElement).toBe(reopenedClose);
    await act(async () => {
      reopenedClose.click();
    });
    expect(container.querySelector('[role="dialog"][aria-label="알림"]')).toBeNull();
    expect(document.activeElement).toBe(bellButton);
  });

  it("moves focus into ActionMenu on open, roves enabled menuitems via ArrowDown/ArrowUp/Home/End, and closes on outside pointerdown", async () => {
    await render(
      <ActionMenu
        label="Row actions"
        items={[
          { key: "disabled-first", label: "Disabled", disabled: true, onSelect: () => {} },
          { key: "edit", label: "Edit", onSelect: () => {} },
          { key: "duplicate", label: "Duplicate", onSelect: () => {} },
          { key: "delete", label: "Delete", danger: true, onSelect: () => {} },
        ]}
      />,
    );

    const trigger = container.querySelector<HTMLButtonElement>('button[aria-label="Row actions"]')!;
    await act(async () => {
      trigger.click();
    });

    const menu = container.querySelector<HTMLElement>('[role="menu"]')!;
    expect(menu).not.toBeNull();
    expect(menu.className).toContain("max-w-[calc(100vw-1.5rem)]");

    const items = Array.from(menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'));
    expect(document.activeElement).toBe(items[1]); // First enabled ("Edit")

    await act(async () => {
      items[1].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
    });
    expect(document.activeElement).toBe(items[2]); // "Duplicate"

    await act(async () => {
      items[2].dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true, cancelable: true }));
    });
    expect(document.activeElement).toBe(items[3]); // "Delete"

    await act(async () => {
      items[3].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
    });
    expect(document.activeElement).toBe(items[1]); // Wraps to "Edit"

    await act(async () => {
      items[1].dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true, cancelable: true }));
    });
    expect(document.activeElement).toBe(items[3]); // Wraps back to "Delete"

    await act(async () => {
      items[3].dispatchEvent(new KeyboardEvent("keydown", { key: "Home", bubbles: true, cancelable: true }));
    });
    expect(document.activeElement).toBe(items[1]); // "Edit"

    const outside = document.createElement("div");
    document.body.appendChild(outside);
    await act(async () => {
      outside.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    });
    expect(container.querySelector('[role="menu"]')).toBeNull();
    outside.remove();
  });
});
