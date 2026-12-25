import type { KeyboardEvent } from "react";

const ITEMS = '[role^="menuitem"]:not(:disabled)';

export function focusMenuItem(menu: HTMLElement | null, selector = ITEMS) {
  (menu?.querySelector<HTMLElement>(selector) ?? menu?.querySelector<HTMLElement>(ITEMS))?.focus({ preventScroll: true });
}

export function handleMenuKeys(event: KeyboardEvent, menu: HTMLElement | null, close: () => void) {
  if (event.key === "Tab") {
    close();
    return;
  }
  if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
  const items = Array.from(menu?.querySelectorAll<HTMLElement>(ITEMS) ?? []);
  if (!items.length) return;
  event.preventDefault();
  const current = items.indexOf(document.activeElement as HTMLElement);
  const next = event.key === "Home" ? 0
    : event.key === "End" ? items.length - 1
      : event.key === "ArrowDown" ? (current + 1) % items.length
        : current <= 0 ? items.length - 1 : current - 1;
  items[next]?.focus({ preventScroll: true });
}
