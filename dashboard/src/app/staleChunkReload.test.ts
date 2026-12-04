// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import { reloadIfRedeployed } from "./staleChunkReload";

const indexHtml = (entry: string) => `<!doctype html><html><head><script type="module" crossorigin src="/assets/${entry}"></script></head></html>`;

// A page running `running` while the server's index.html points at `served`; `tab` is the tab's sessionStorage.
function page(running: string, served: string | Error, tab = new Map<string, string>()) {
  const reload = vi.fn();
  const win = {
    location: { href: "http://dash.test/stats", reload },
    document: new DOMParser().parseFromString(indexHtml(running), "text/html"),
    fetch: vi.fn(async () => {
      if (served instanceof Error) throw served;
      return new Response(indexHtml(served));
    }),
    sessionStorage: {
      getItem: (key: string) => tab.get(key) ?? null,
      setItem: (key: string, value: string) => void tab.set(key, value),
    },
  };
  return { win: win as unknown as Window, reload, tab };
}

describe("reloadIfRedeployed", () => {
  it("reloads when the server now serves another build", async () => {
    const { win, reload } = page("index-a.js", "index-b.js");
    await reloadIfRedeployed(win);
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("leaves the error on screen when the server still serves this build, however late the failure arrives", async () => {
    const { win, reload } = page("index-a.js", "index-a.js");
    await reloadIfRedeployed(win);
    expect(reload).not.toHaveBeenCalled();
  });

  it("still recovers a tab that already reloaded once when a later deploy removes a route it opens for the first time", async () => {
    const tab = new Map<string, string>();
    await reloadIfRedeployed(page("index-z.js", "index-a.js", tab).win);
    const later = page("index-a.js", "index-b.js", tab);
    await reloadIfRedeployed(later.win);
    expect(later.reload).toHaveBeenCalledTimes(1);
  });

  it("does not reload toward the same build twice when the reload lands on the old page again", async () => {
    const tab = new Map<string, string>();
    await reloadIfRedeployed(page("index-a.js", "index-b.js", tab).win);
    const again = page("index-a.js", "index-b.js", tab);
    await reloadIfRedeployed(again.win);
    expect(again.reload).not.toHaveBeenCalled();
  });

  it("does nothing when index.html cannot be fetched", async () => {
    const { win, reload } = page("index-a.js", new Error("offline"));
    await reloadIfRedeployed(win);
    expect(reload).not.toHaveBeenCalled();
  });
});
