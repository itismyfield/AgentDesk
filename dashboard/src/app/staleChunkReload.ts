const RELOADED_TO_KEY = "agentdesk.stale-chunk-reloaded-to";
const ENTRY_SCRIPT = 'script[type="module"][src]';

function entryUrl(doc: Document, base: string): string | null {
  const src = doc.querySelector(ENTRY_SCRIPT)?.getAttribute("src");
  return src ? new URL(src, base).href : null;
}

/**
 * Reload only when the server now serves a different build than this page runs, so a chunk that is really missing
 * (or a network blip) leaves the error on screen instead of reloading. The stored target stops a second reload
 * toward the same build if the reload somehow lands on the old page again.
 */
export async function reloadIfRedeployed(win: Window = window): Promise<void> {
  const base = win.location.href;
  let latest: string | null;
  try {
    const response = await win.fetch(new URL("/index.html", base), { cache: "no-store" });
    latest = entryUrl(new DOMParser().parseFromString(await response.text(), "text/html"), base);
  } catch {
    return;
  }
  if (!latest || latest === entryUrl(win.document, base) || win.sessionStorage.getItem(RELOADED_TO_KEY) === latest) return;
  win.sessionStorage.setItem(RELOADED_TO_KEY, latest);
  win.location.reload();
}

/**
 * A tab opened before a deploy still asks for chunk files the deploy removed. Vite reports that as
 * `vite:preloadError` (React.lazy swallows it, so no window `error` fires); the route boundary shows the error
 * until the reload picks up the new build.
 */
export function installStaleChunkReload(win: Window = window): void {
  win.addEventListener("vite:preloadError", () => void reloadIfRedeployed(win));
}
