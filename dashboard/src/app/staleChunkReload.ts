const RELOADED_FROM_KEY = "agentdesk.stale-chunk-reloaded-from";

/**
 * A tab opened before a deploy still asks for chunk files the deploy removed. Vite reports that failure as
 * `vite:preloadError` (React.lazy swallows it, so no window `error` fires); reloading picks up the new build.
 * Reload at most once per build: if the reloaded page is the same build, its failures reach the route boundary
 * however late they arrive, while a tab that later meets another deploy can still recover.
 */
export function installStaleChunkReload(win: Window = window, build: string = import.meta.url): void {
  win.addEventListener("vite:preloadError", (event) => {
    if (win.sessionStorage.getItem(RELOADED_FROM_KEY) === build) return;
    win.sessionStorage.setItem(RELOADED_FROM_KEY, build);
    event.preventDefault();
    win.location.reload();
  });
}
