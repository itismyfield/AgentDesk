import { createElement, lazy, type ComponentProps, type ComponentType, type LazyExoticComponent } from "react";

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
 * (or a network blip) leaves the error on screen instead of reloading. Keep asking while index.html can't be read;
 * after that only the route's "Try again" imports again. The stored target allows one reload per build.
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

const failedRoutes = new Set<() => void>();

/**
 * React.lazy keeps a rejected import for good, so a lazy route swaps in a fresh one when the user retries; the new
 * import fails through Vite's preloadError again, which reruns the build check above.
 */
export function lazyRoute<T extends ComponentType<any>>(load: () => Promise<{ default: T }>): ComponentType<ComponentProps<T>> {
  const fresh = (): LazyExoticComponent<T> =>
    lazy(() =>
      load().catch((error: unknown) => {
        failedRoutes.add(renew);
        throw error;
      }),
    );
  let current = fresh();
  const renew = () => {
    current = fresh();
  };
  return (props: ComponentProps<T>) => createElement(current, props);
}

/** Makes the next render of every route whose chunk failed to load import it again. */
export function retryFailedRoutes(): void {
  for (const renew of failedRoutes) renew();
  failedRoutes.clear();
}
