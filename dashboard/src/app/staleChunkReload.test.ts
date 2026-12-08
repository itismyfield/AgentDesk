// @vitest-environment happy-dom
import { act, createElement, Suspense, type ComponentType } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RouteErrorBoundary } from "./RouteErrorBoundary";
import { MAX_ATTEMPTS, installStaleChunkReload, lazyRoute } from "./staleChunkReload";

const indexHtml = (entry: string) => `<!doctype html><html><head><script type="module" crossorigin src="/assets/${entry}"></script></head></html>`;

// Successive answers of /index.html: a build's entry file, "missing" while a deploy swaps dist, or "offline".
// The last answer repeats.
let answers: string[] = [];
const serve = (...next: string[]) => {
  answers = next;
};

// A page of a tab running `running`, with the handler installed as main.tsx does. `storage` is the tab's
// sessionStorage, which survives reloads.
function openPage(running: string, storage = new Map<string, string>()) {
  const reload = vi.fn();
  const fetch = vi.fn(async () => {
    const answer = answers.length > 1 ? answers.shift()! : answers[0];
    if (answer === "offline") throw new TypeError("Failed to fetch");
    if (answer === "missing") return { ok: false, text: async () => "Not Found" };
    return { ok: true, text: async () => indexHtml(answer) };
  });
  const win = Object.assign(new EventTarget(), {
    location: { href: "http://dash.test/", reload },
    document: new DOMParser().parseFromString(indexHtml(running), "text/html"),
    fetch,
    sessionStorage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => void storage.set(key, value),
    },
  });
  installStaleChunkReload(win as unknown as Window);
  // What Vite does when a lazy route's chunk is gone.
  const openMissingRoute = () => win.dispatchEvent(new Event("vite:preloadError"));
  // A route chunk that stays gone; browsers that cache a failed module import also answer this way.
  const missingChunk = async () => {
    openMissingRoute();
    throw new TypeError("Failed to fetch dynamically imported module");
  };
  // The stylesheet link Vite adds for a route's CSS fails to load.
  const failStylesheet = () => {
    const link = win.document.head.appendChild(win.document.createElement("link"));
    link.rel = "stylesheet";
    link.dispatchEvent(new Event("error"));
  };
  return { reload, fetch, storage, openMissingRoute, missingChunk, failStylesheet };
}

const mounted: Root[] = [];

// Renders a lazy route under the route boundary as AppShell does and lets the build checks run out.
async function showRoute(load: () => Promise<{ default: ComponentType }>) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.spyOn(console, "error").mockImplementation(() => {});
  const container = document.createElement("div");
  const root = createRoot(container);
  mounted.push(root);
  const step = async (run: () => void) => {
    await act(async () => run());
    await vi.runAllTimersAsync();
  };
  const route = createElement(Suspense, null, createElement(lazyRoute(load)));
  await step(() => root.render(createElement(RouteErrorBoundary, { resetKey: "/stats", isKo: false, onGoHome() {} }, route)));
  const retry = () => step(() => container.querySelector<HTMLButtonElement>('[data-testid="route-error-retry"]')!.click());
  return { container, retry };
}

describe("installStaleChunkReload", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(async () => {
    for (const root of mounted.splice(0)) await act(async () => root.unmount());
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("reloads into the new build when a route opened after the deploy is gone", async () => {
    serve("index-b.js");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.reload).toHaveBeenCalledTimes(1);
    expect([...page.storage.values()]).toEqual(["http://dash.test/assets/index-b.js"]);
  });

  it("keeps asking while the deploy swaps dist and reloads once the new build is served", async () => {
    serve("missing", "offline", "index-b.js");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(3);
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("leaves the error on screen when the server still serves this build", async () => {
    serve("index-a.js");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.reload).not.toHaveBeenCalled();
  });

  it("a blip on this build does not use up the reload a later deploy needs", async () => {
    serve("index-a.js");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.reload).not.toHaveBeenCalled();

    serve("index-b.js");
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("reloads toward a build once per tab, even if the reload lands on the old page again", async () => {
    serve("index-b.js");
    const first = openPage("index-a.js");
    first.openMissingRoute();
    await vi.runAllTimersAsync();
    const again = openPage("index-a.js", first.storage);
    again.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(first.reload).toHaveBeenCalledTimes(1);
    expect(again.reload).not.toHaveBeenCalled();
  });

  it("runs one check for imports that fail together", async () => {
    serve("index-b.js");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(1);
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("stops asking when index.html never comes back", async () => {
    serve("offline");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS);
    expect(page.reload).not.toHaveBeenCalled();
  });

  it("after the checks give up, one Try again opens the build now served and reloads at most once per tab", async () => {
    serve("offline");
    const page = openPage("index-a.js");
    const view = await showRoute(page.missingChunk);
    expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS);
    serve("index-b.js");
    await view.retry();
    expect(page.reload).toHaveBeenCalledTimes(1);
    await view.retry();
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("a Try again the browser still rejects from its module cache reloads this build once the server answers", async () => {
    serve("offline");
    const page = openPage("index-a.js");
    const view = await showRoute(page.missingChunk);
    await view.retry();
    expect(page.reload).not.toHaveBeenCalled();
    serve("index-a.js");
    await view.retry();
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("a Try again after a stylesheet failed reloads instead of showing the route without its CSS", async () => {
    serve("offline");
    const page = openPage("index-a.js");
    let imports = 0;
    const view = await showRoute(async () => {
      if (imports++ > 0) return { default: () => createElement("p", { "data-testid": "route-view" }) };
      page.failStylesheet();
      return page.missingChunk();
    });
    serve("index-a.js");
    await view.retry();
    expect(page.reload).toHaveBeenCalledTimes(1);
    expect(view.container.querySelector('[data-testid="route-view"]')).toBeNull();
  });
});
