const RELOADED_AT_KEY = "agentdesk.stale-chunk-reload-at";
// Long enough to cover the reload and boot; a chunk still missing after that is a real error for the route boundary.
const RELOAD_GUARD_MS = 30_000;

/**
 * A tab opened before a deploy still asks for chunk files the deploy removed. Vite reports that failure as
 * `vite:preloadError` (React.lazy swallows it, so no window `error` fires); reloading picks up the new build.
 */
export function installStaleChunkReload(win: Window = window): void {
  win.addEventListener("vite:preloadError", (event) => {
    const now = Date.now();
    if (now - Number(win.sessionStorage.getItem(RELOADED_AT_KEY) ?? 0) < RELOAD_GUARD_MS) return;
    win.sessionStorage.setItem(RELOADED_AT_KEY, String(now));
    event.preventDefault();
    win.location.reload();
  });
}
