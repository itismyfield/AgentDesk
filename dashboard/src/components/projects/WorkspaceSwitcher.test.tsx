// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, useLocation } from "react-router";
import { afterEach, beforeEach, expect, it } from "vitest";
import { WorkspaceSwitcher } from "./WorkspaceSwitcher";
import { ProjectScopeProvider } from "./workspaces";

let root: Root;
let container: HTMLDivElement;
const place = () => container.querySelector("output")!.textContent;
const trigger = () => container.querySelector<HTMLButtonElement>("[data-testid=workspace-switcher]")!;
const press = (key: string) => act(async () => {
  document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
});

function Place() {
  const { pathname, search } = useLocation();
  return <output>{pathname + search}</output>;
}

beforeEach(async () => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  await act(async () => root.render(
    <MemoryRouter initialEntries={["/projects?mode=legacy&campaign=one"]}>
      <ProjectScopeProvider digest={{ data: { legacy: [] }, failed: false, at: null }}>
        <WorkspaceSwitcher isKo />
        <Place />
      </ProjectScopeProvider>
    </MemoryRouter>,
  ));
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

it("moves through the menu with the arrow keys and leaves the open project when the workspace changes", async () => {
  await act(async () => trigger().click());
  expect(document.activeElement?.textContent).toContain("AgentDesk");
  await press("ArrowDown");
  expect(document.activeElement?.textContent).toContain("일상");
  await act(async () => (document.activeElement as HTMLButtonElement).click());
  expect(place()).toBe("/projects");
  expect(trigger().getAttribute("aria-label")).toBe("워크스페이스: 일상");
  expect(document.activeElement).toBe(trigger());
});

it("keeps the open project when the same workspace is chosen, and closes on Tab", async () => {
  await act(async () => trigger().click());
  await act(async () => (document.activeElement as HTMLButtonElement).click());
  expect(place()).toBe("/projects?mode=legacy&campaign=one");
  await act(async () => trigger().click());
  await press("Tab");
  expect(container.querySelector("[role=menu]")).toBeNull();
});
