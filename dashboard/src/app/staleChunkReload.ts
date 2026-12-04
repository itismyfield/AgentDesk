const RELOADED_TO_KEY = "agentdesk.stale-chunk-reloaded-to";
const ENTRY_SCRIPT = 'script[type="module"][src]';
// A deploy swaps dist by rename, so index.html can be missing for a moment; keep asking for about half a minute.
export const RETRY_MS = 2_000;
export const MAX_ATTEMPTS = 15;

function entryUrl(doc: Document, base: string): string | null {
  const src = doc.querySelector(ENTRY_SCRIPT)?.getAttribute("src");
  return src ? new URL(src, base).href : null;
}

/** Entry script of the build the server serves now, or null while index.html is missing or unreachable. */
async function servedEntry(win: Window): Promise<string | null> {
  const base = win.location.href;
  try {
    const response = await win.fetch(new URL("/index.html", base), { cache: "no-store" });
    if (!response.ok) return null;
    return entryUrl(new DOMParser().parseFromString(await response.text(), "text/html"), base);
  } catch {
    return null;
  }
}

/**
 * Reload only when the server now serves a different build than this page runs, so a chunk that is really missing
 * (or a network blip) leaves the error on screen instead of reloading. React.lazy keeps the failed import, so nothing
 * else retries the route: keep asking while index.html can't be read. The stored target allows one reload per build.
 */
async function reloadIfRedeployed(win: Window): Promise<void> {
  let latest = await servedEntry(win);
  for (let attempt = 1; !latest && attempt < MAX_ATTEMPTS; attempt += 1) {
    await new Promise((resolve) => setTimeout(resolve, RETRY_MS));
    latest = await servedEntry(win);
  }
  if (!latest || latest === entryUrl(win.document, win.location.href) || win.sessionStorage.getItem(RELOADED_TO_KEY) === latest) return;
  win.sessionStorage.setItem(RELOADED_TO_KEY, latest);
  win.location.reload();
}

/**
 * A tab opened before a deploy still asks for chunk files the deploy removed. Vite reports that as
 * `vite:preloadError` (React.lazy swallows it, so no window `error` fires); the route boundary shows the error
 * until the reload picks up the new build. One check runs at a time however many imports fail together.
 */
export function installStaleChunkReload(win: Window = window): void {
  let checking = false;
  win.addEventListener("vite:preloadError", () => {
    if (checking) return;
    checking = true;
    void reloadIfRedeployed(win).finally(() => {
      checking = false;
    });
  });
}
