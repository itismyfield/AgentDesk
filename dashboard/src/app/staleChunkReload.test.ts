import { afterEach, describe, expect, it, vi } from "vitest";
import { installStaleChunkReload } from "./staleChunkReload";

// One page load of one build; documents in the same tab share sessionStorage.
function loadPage(store: Map<string, string>, build: string) {
  const reload = vi.fn();
  const win = Object.assign(new EventTarget(), {
    location: { reload },
    sessionStorage: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    },
  });
  installStaleChunkReload(win as unknown as Window, build);
  const failChunk = () => {
    const event = new Event("vite:preloadError", { cancelable: true });
    win.dispatchEvent(event);
    return event.defaultPrevented;
  };
  return { reload, failChunk };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("installStaleChunkReload", () => {
  it("reloads the tab when a lazy chunk fails to load", () => {
    const page = loadPage(new Map(), "index-a.js");
    expect(page.failChunk()).toBe(true);
    expect(page.reload).toHaveBeenCalledTimes(1);
  });

  it("does not reload the reloaded page of the same build again, even when its failure arrives late", () => {
    vi.useFakeTimers();
    const tab = new Map<string, string>();
    loadPage(tab, "index-a.js").failChunk();
    const reloaded = loadPage(tab, "index-a.js");
    vi.advanceTimersByTime(31_000);
    expect(reloaded.failChunk()).toBe(false);
    expect(reloaded.reload).not.toHaveBeenCalled();
  });

  it("recovers again when the tab later meets another deploy, once per build", () => {
    const tab = new Map<string, string>();
    loadPage(tab, "index-a.js").failChunk();
    const afterDeploy = loadPage(tab, "index-b.js");
    expect(afterDeploy.failChunk()).toBe(true);
    expect(afterDeploy.reload).toHaveBeenCalledTimes(1);
    expect(loadPage(tab, "index-b.js").failChunk()).toBe(false);
  });
});
