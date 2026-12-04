import { afterEach, describe, expect, it, vi } from "vitest";
import { installStaleChunkReload } from "./staleChunkReload";

function fakeWindow() {
  const store = new Map<string, string>();
  const reload = vi.fn();
  const win = Object.assign(new EventTarget(), {
    location: { reload },
    sessionStorage: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    },
  });
  installStaleChunkReload(win as unknown as Window);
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
    const { reload, failChunk } = fakeWindow();
    expect(failChunk()).toBe(true);
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("lets the error reach the route boundary when the chunk is still missing right after a reload", () => {
    vi.useFakeTimers();
    const { reload, failChunk } = fakeWindow();
    failChunk();
    vi.advanceTimersByTime(5_000);
    expect(failChunk()).toBe(false);
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("reloads again for a later deploy in the same tab", () => {
    vi.useFakeTimers();
    const { reload, failChunk } = fakeWindow();
    failChunk();
    vi.advanceTimersByTime(60 * 60_000);
    expect(failChunk()).toBe(true);
    expect(reload).toHaveBeenCalledTimes(2);
  });
});
