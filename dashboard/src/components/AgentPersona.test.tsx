// @vitest-environment happy-dom

import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { DONE_TURN_S } from "open-bot-avatar";
import AgentPersona, { type PersonaState } from "./AgentPersona";

let root: Root | null = null;
let container: HTMLDivElement | null = null;
afterEach(async () => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  await act(async () => root?.unmount());
  container?.remove();
  root = null;
  container = null;
});

async function render(element: React.ReactNode) {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root?.render(element));
  return container;
}

const idleAgent = { id: "chef-goat", name: "Chef", name_ko: "최고의 셰프", status: "idle" as const };
const secondAgent = { id: "game-manager", name: "GM", name_ko: "게임 매니저", status: "idle" as const };
const thirdAgent = { id: "story-writer", name: "SW", name_ko: "스토리 라이터", status: "idle" as const };
const workingAgent = { id: "chef-goat", name: "Chef", name_ko: "최고의 셰프", status: "working" as const };

it("mounts the live 3D avatar automatically when working and pauses it while scrolled offscreen", async () => {
  let ioCallback: IntersectionObserverCallback | null = null;
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(cb: IntersectionObserverCallback) {
        ioCallback = cb;
      }
      observe() {}
      disconnect() {}
    },
  );

  const target = await render(<AgentPersona agent={workingAgent} size={40} />);
  const persona = () => target.querySelector('[role="img"]');
  expect(persona()?.getAttribute("aria-label")).toBe("최고의 셰프 · 작업 중");
  expect(persona()?.getAttribute("data-persona-motion")).toBe("live");
  expect(persona()?.querySelector("img")).toBeNull();
  expect(persona()?.querySelector("span[aria-hidden] span")?.childElementCount).toBeGreaterThan(0);

  await act(async () => {
    ioCallback?.([{ isIntersecting: false } as IntersectionObserverEntry], {} as IntersectionObserver);
  });
  expect(persona()?.getAttribute("data-persona-motion")).toBe("blink");
  expect(persona()?.querySelector("img")).not.toBeNull();

  await act(async () => {
    ioCallback?.([{ isIntersecting: true } as IntersectionObserverEntry], {} as IntersectionObserver);
  });
  expect(persona()?.getAttribute("data-persona-motion")).toBe("live");
});

it("upgrades single-avatar rows on mouse hover and clears hover on leave, blur, or state change", async () => {
  const target = await render(
    <button type="button">
      <AgentPersona agent={idleAgent} size={32} />
      <span data-testid="name">최고의 셰프</span>
    </button>,
  );
  const button = target.querySelector("button")!;
  const nameEl = target.querySelector('[data-testid="name"]')!;
  const persona = () => target.querySelector('[role="img"]')!;
  expect(persona().getAttribute("data-persona-motion")).toBe("blink");

  await act(async () => {
    button.dispatchEvent(new PointerEvent("pointerenter", { pointerType: "touch" }));
  });
  expect(persona().getAttribute("data-persona-motion")).toBe("blink");

  await act(async () => {
    button.dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
  });
  expect(persona().getAttribute("data-persona-motion")).toBe("live");

  await act(async () => {
    persona().dispatchEvent(new PointerEvent("pointerleave", { pointerType: "mouse", relatedTarget: nameEl }));
  });
  expect(persona().getAttribute("data-persona-motion")).toBe("live");

  await act(async () => {
    window.dispatchEvent(new Event("blur"));
  });
  expect(persona().getAttribute("data-persona-motion")).toBe("blink");

  await act(async () => {
    button.dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
  });
  expect(persona().getAttribute("data-persona-motion")).toBe("live");
  await act(async () => {
    root?.render(
      <button type="button">
        <AgentPersona agent={idleAgent} state="waiting" size={32} />
        <span data-testid="name">최고의 셰프</span>
      </button>,
    );
  });
  expect(persona().getAttribute("data-persona-motion")).toBe("live");
  await act(async () => {
    root?.render(
      <button type="button">
        <AgentPersona agent={idleAgent} size={32} />
        <span data-testid="name">최고의 셰프</span>
      </button>,
    );
  });
  expect(persona().getAttribute("data-persona-motion")).toBe("blink");
});

it("celebrates once when work finishes and settles back, but not after a wait", async () => {
  vi.useFakeTimers();
  try {
    const target = await render(<AgentPersona agent={idleAgent} state="working" size={32} />);
    const show = (state: PersonaState) => act(async () => root?.render(<AgentPersona agent={idleAgent} state={state} size={32} />));
    const motion = () => target.querySelector('[role="img"]')?.getAttribute("data-persona-motion");
    await show("idle");
    expect(motion()).toBe("live");
    await act(async () => vi.advanceTimersByTime(DONE_TURN_S * 1000));
    expect(motion()).toBe("blink");
    await show("waiting");
    expect(motion()).toBe("live");
    await show("idle");
    expect(motion()).toBe("blink");
  } finally {
    vi.useRealTimers();
  }
});

it("draws a different still for each state an agent can be in under reduced motion", async () => {
  vi.spyOn(window, "matchMedia").mockImplementation(
    (query: string) => ({ matches: true, media: query, addEventListener: vi.fn(), removeEventListener: vi.fn() }) as unknown as MediaQueryList,
  );
  const states: PersonaState[] = ["idle", "working", "waiting", "stuck"];
  const target = await render(states.map((state) => <AgentPersona key={state} agent={idleAgent} state={state} size={32} />));
  expect(new Set([...target.querySelectorAll("img")].map((img) => img.src)).size).toBe(states.length);
  expect([...target.querySelectorAll('[role="img"]')].map((el) => el.getAttribute("aria-label"))).toEqual(
    ["쉬는 중", "작업 중", "기다림", "멈춤 의심"].map((label) => `최고의 셰프 · ${label}`),
  );
});

it("scopes hover to individual avatars inside multi-avatar buttons", async () => {
  const target = await render(
    <button type="button">
      <AgentPersona agent={idleAgent} size={24} />
      <AgentPersona agent={secondAgent} size={24} />
      <AgentPersona agent={thirdAgent} size={24} />
      <span>나머지 3명</span>
    </button>,
  );
  const button = target.querySelector("button")!;
  const personas = () => [...target.querySelectorAll('[role="img"]')];

  await act(async () => {
    button.dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
  });
  expect(personas().map((el) => el.getAttribute("data-persona-motion"))).toEqual(["blink", "blink", "blink"]);

  await act(async () => {
    personas()[1].dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
  });
  expect(personas().map((el) => el.getAttribute("data-persona-motion"))).toEqual(["blink", "live", "blink"]);

  await act(async () => {
    personas()[1].dispatchEvent(new PointerEvent("pointerleave", { pointerType: "mouse", relatedTarget: button }));
  });
  expect(personas().map((el) => el.getAttribute("data-persona-motion"))).toEqual(["blink", "blink", "blink"]);
});

it("falls back to static stills and skips hover upgrades when prefers-reduced-motion is active", async () => {
  vi.spyOn(window, "matchMedia").mockImplementation(
    (query: string) =>
      ({
        matches: query === "(prefers-reduced-motion: reduce)",
        media: query,
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      }) as unknown as MediaQueryList,
  );

  const target = await render(
    <button type="button">
      <AgentPersona agent={idleAgent} size={32} />
      <AgentPersona agent={workingAgent} size={32} />
    </button>,
  );
  const personas = () => [...target.querySelectorAll('[role="img"]')];
  expect(personas().map((el) => el.getAttribute("data-persona-motion"))).toEqual(["still", "still"]);
  expect(decodeURIComponent(personas()[0].querySelector("img")?.getAttribute("src") ?? "")).not.toContain("@keyframes");

  await act(async () => {
    personas()[0].dispatchEvent(new PointerEvent("pointerenter", { pointerType: "mouse" }));
  });
  expect(personas()[0].getAttribute("data-persona-motion")).toBe("still");
});
