// @vitest-environment happy-dom
import { act, createElement, Suspense, type ComponentType } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RouteErrorBoundary } from "./RouteErrorBoundary";
import { MAX_ATTEMPTS, RETRY_MS, installStaleChunkReload, lazyRoute } from "./staleChunkReload";

const indexHtml = (entry: string) => `<!doctype html><html><head><script type="module" crossorigin src="/assets/${entry}"></script></head></html>`;

// Successive answers of /index.html: a build's entry file, "missing" while a deploy swaps dist, "offline", or "held"
// (answers what the page releases it with, "missing" by default). The last answer repeats.
let answers: string[] = [];
const serve = (...next: string[]) => {
  answers = next;
};

// A page of a tab running `running`, with the handler installed as main.tsx does. `storage` is the tab's
// sessionStorage, which survives reloads.
function openPage(running: string, storage = new Map<string, string>()) {
  const reload = vi.fn();
  let release = (_answer: string) => {};
  const fetch = vi.fn(async () => {
    let answer = answers.length > 1 ? answers.shift()! : answers[0];
    if (answer === "held") answer = await new Promise<string>((resolve) => (release = resolve));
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
  return { reload, fetch, storage, openMissingRoute, missingChunk, failStylesheet, release: (answer = "missing") => release(answer) };
}

const mounted: Root[] = [];

// Renders lazy routes under the route boundary as AppShell does, opening the first, and lets the build checks run out.
async function showRoute(...loads: (() => Promise<{ default: ComponentType }>)[]) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.spyOn(console, "error").mockImplementation(() => {});
  const container = document.createElement("div");
  const root = createRoot(container);
  mounted.push(root);
  const step = async (run: () => void) => {
    await act(async () => run());
    await vi.runAllTimersAsync();
  };
  const routes = loads.map((load) => createElement(Suspense, null, createElement(lazyRoute(load))));
  const open = (index: number) =>
    step(() => root.render(createElement(RouteErrorBoundary, {
      resetKey: `/${index}`, isKo: false, onGoHome() {}, children: routes[index],
    })));
  await open(0);
  const retry = () => step(() => container.querySelector<HTMLButtonElement>('[data-testid="route-error-retry"]')!.click());
  return { container, retry, open, unmount: () => act(async () => root.unmount()) };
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

  it("a Try again on one route leaves no same-build reload to another failed route opened later", async () => {
    serve("offline");
    const page = openPage("index-a.js");
    const view = await showRoute(page.missingChunk, page.missingChunk);
    await view.open(1);
    await view.retry();
    serve("index-a.js");
    await view.open(0);
    expect(page.reload).not.toHaveBeenCalled();
    await view.retry();
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("a Try again after a stylesheet failed keeps asking while a deploy swaps dist", async () => {
    serve("offline");
    const page = openPage("index-a.js");
    page.failStylesheet();
    const view = await showRoute(page.missingChunk);
    expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS);
    serve("missing", "index-b.js");
    await view.retry();
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("a Try again during the last pending automatic check still recovers when that check fails", async () => {
    serve(...Array<string>(MAX_ATTEMPTS - 1).fill("offline"), "held");
    const page = openPage("index-a.js");
    page.failStylesheet();
    const view = await showRoute(page.missingChunk);
    serve("index-b.js");
    await view.retry();
    page.release();
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS + 1);
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("leaving the failed route drops its pending Try again so the screen opened next is not reloaded", async () => {
    serve(...Array<string>(MAX_ATTEMPTS - 1).fill("offline"), "held");
    const page = openPage("index-a.js");
    page.failStylesheet();
    const view = await showRoute(page.missingChunk, async () => ({ default: () => createElement("p") }));
    await view.retry();
    await view.open(1);
    serve("index-a.js");
    page.release();
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS);
    expect(page.reload).not.toHaveBeenCalled();
  });

  it.each([["index-b.js", 1], ["index-a.js", 0]])(
    "a route that also fails after leaving the retried one gets a check of its own (serving %s reloads %i times)",
    async (served, reloads) => {
      serve(...Array<string>(MAX_ATTEMPTS - 1).fill("offline"), "held");
      const page = openPage("index-a.js");
      page.failStylesheet();
      const view = await showRoute(page.missingChunk, page.missingChunk);
      await view.retry();
      await view.open(1);
      serve(served as string);
      page.release();
      await vi.runAllTimersAsync();
      expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS + 1);
      expect(page.reload).toHaveBeenCalledTimes(reloads as number);
    },
  );

  it("chunks of one route failing while its check runs share that check's attempts", async () => {
    serve("missing");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    await vi.advanceTimersByTimeAsync(RETRY_MS * 3);
    page.openMissingRoute();
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS);
  });

  it("a chunk failure landing after the route boundary unmounts does not reload the screen shown instead", async () => {
    serve(...Array<string>(MAX_ATTEMPTS - 1).fill("offline"), "held");
    const page = openPage("index-a.js");
    page.failStylesheet();
    let failAudit = () => {};
    const audit = () => new Promise<never>((_, reject) => (failAudit = () => void page.missingChunk().catch(reject)));
    const view = await showRoute(page.missingChunk, audit);
    await view.open(1);
    await view.unmount();
    failAudit();
    serve("index-b.js");
    page.release();
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(MAX_ATTEMPTS);
    expect(page.reload).not.toHaveBeenCalled();

    // Signed in again: the next route fails over the network, after the boundary mounted.
    await showRoute(() => Promise.resolve().then(page.missingChunk));
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("a second chunk failure while the check waits on the old build asks again and finds the new one", async () => {
    serve("held");
    const page = openPage("index-a.js");
    page.openMissingRoute();
    serve("index-b.js");
    page.openMissingRoute();
    page.release("index-a.js");
    await vi.runAllTimersAsync();
    expect(page.fetch).toHaveBeenCalledTimes(2);
    expect(page.reload).toHaveBeenCalledTimes(1);
  });
});
