// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it } from "vitest";
import { ShareRows, shareText } from "./ShareRows";

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

it("rounds list shares and marks tiny ones", () => {
  expect([0, 0.4, 62.6].map(shareText)).toEqual(["0%", "<1%", "63%"]);
});

it("shows the first rows with a button for the rest and measures shares against the given total", async () => {
  const items = Array.from({ length: 12 }, (_, index) => ({ id: `s${index}`, label: `Skill ${index}`, value: 12 - index }));
  await act(async () => root.render(
    <ShareRows items={items} total={120} ariaLabel="Skills" format={String} rowLabel={(label, value, share) => `${label}, ${value}, ${share}`} onSelect={() => undefined} moreLabel={(rest) => `${rest} more`} />,
  ));
  const rows = () => Array.from(container.querySelectorAll<HTMLButtonElement>("[data-share-row]"));
  expect(rows()).toHaveLength(8);
  expect(rows()[0].getAttribute("aria-label")).toBe("Skill 0, 12, 10%");
  const more = Array.from(container.querySelectorAll("button")).find((button) => button.textContent === "4 more")!;
  await act(async () => more.click());
  expect(rows()).toHaveLength(12);
});
