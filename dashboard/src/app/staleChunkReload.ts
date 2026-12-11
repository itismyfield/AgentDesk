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
 * The page the checks act on, whether one of its stylesheets failed, the check now running and the one asked after.
 * `suspended` once no route boundary is mounted (e.g. signed out): nothing may reload the screen shown instead.
 */
interface Page {
  win: Window;
  styleFailed: boolean;
  suspended: boolean;
  check: Check | null;
  followUp: FollowUp | null;
}
interface Check {
  sameBuild: boolean;
  visit: number;
}
// A failure on the running check's own visit is asked again only if that check found this build
// (`onlyAfterSameBuild`); when it gave up, asking again would only double the attempts.
interface FollowUp {
  sameBuild: boolean;
  onlyAfterSameBuild: boolean;
}
type Outcome = "reloaded" | "same_build" | "stopped";
let installed: Page | null = null;
let mountedBoundaries = 0;
// Bumped when the user leaves a route; a failure on the same visit belongs to the check already running.
let routeVisit = 0;

/**
 * Reload only when the server now serves a different build than this page runs, so a chunk that is really missing
 * (or a network blip) leaves the error on screen instead of reloading. Keep asking while index.html can't be read.
 * The stored target allows one reload per build; this build reloads only for a user's "Try again" (`sameBuild`).
 */
async function reloadIfRedeployed(page: Page, check: Check): Promise<Outcome> {
  const { win } = page;
  let latest = await servedEntry(win);
  for (let attempt = 1; !latest && attempt < MAX_ATTEMPTS; attempt += 1) {
    await new Promise((resolve) => setTimeout(resolve, RETRY_MS));
    latest = await servedEntry(win);
  }
  if (!latest || page.suspended) return "stopped";
  if (latest === entryUrl(win.document, win.location.href)) {
    if (!check.sameBuild) return "same_build";
    win.location.reload();
    return "reloaded";
  }
  if (win.sessionStorage.getItem(RELOADED_TO_KEY) === latest) return "stopped";
  win.sessionStorage.setItem(RELOADED_TO_KEY, latest);
  win.location.reload();
  return "reloaded";
}

/**
 * One check runs at a time; a "Try again" while it runs lets it reload this build too. A request that arrives while
 * it runs gets one full check of its own if that one ends without reloading.
 */
function startCheck(page: Page, sameBuild: boolean): void {
  if (page.suspended) return;
  if (page.check) {
    if (sameBuild) {
      page.check.sameBuild = true;
      page.followUp = { sameBuild, onlyAfterSameBuild: false };
    } else {
      page.followUp ??= { sameBuild, onlyAfterSameBuild: page.check.visit === routeVisit };
    }
    return;
  }
  const check = { sameBuild, visit: routeVisit };
  page.check = check;
  void reloadIfRedeployed(page, check)
    .catch((): Outcome => "stopped")
    .then((outcome) => {
      const next = page.followUp;
      page.check = null;
      page.followUp = null;
      if (!next || outcome === "reloaded" || (next.onlyAfterSameBuild && outcome !== "same_build")) return;
      startCheck(page, next.sameBuild);
    });
}

/**
 * A tab opened before a deploy still asks for chunk files the deploy removed. Vite reports that as
 * `vite:preloadError` (React.lazy swallows it, so no window `error` fires); the route boundary shows the error
 * until the reload picks up the new build.
 */
export function installStaleChunkReload(win: Window = window): void {
  const page: Page = { win, styleFailed: false, suspended: false, check: null, followUp: null };
  installed = page;
  const markStyleFailure = (event: Event) => {
    if (event.target instanceof Element && event.target.matches('link[rel="stylesheet"]')) page.styleFailed = true;
  };
  win.document.addEventListener("error", markStyleFailure, true);
  win.addEventListener("vite:preloadError", () => startCheck(page, false));
}

const failedRoutes = new Set<() => void>();
// Set from a "Try again" click until the boundary has rendered the route again, so only that import may reload.
let retrying = false;

/**
 * React.lazy keeps a rejected import for good, so a lazy route swaps in a fresh one when the user retries. Browsers
 * that cache the failed module reject that again, so a failed retry falls back to reloading the document.
 */
export function lazyRoute<T extends ComponentType<any>>(load: () => Promise<{ default: T }>): ComponentType<ComponentProps<T>> {
  const fresh = (): LazyExoticComponent<T> =>
    lazy(() => {
      const asked = retrying ? routeVisit : -1;
      return load().catch((error: unknown) => {
        failedRoutes.add(renew);
        if (asked === routeVisit && installed) startCheck(installed, true);
        throw error;
      });
    });
  let current = fresh();
  const renew = () => {
    current = fresh();
  };
  return (props: ComponentProps<T>) => createElement(current, props);
}

/**
 * Makes the next render of every route whose chunk failed to load import it again. Call the returned function once
 * the boundary has rendered the route again.
 */
export function retryFailedRoutes(): () => void {
  // Vite never re-adds a stylesheet it already tried, so a route missing its CSS only comes back with a reload.
  if (installed?.styleFailed) {
    startCheck(installed, true);
    return () => {};
  }
  for (const renew of failedRoutes) renew();
  failedRoutes.clear();
  retrying = true;
  return () => {
    retrying = false;
  };
}

/**
 * Leaving the route drops a pending "Try again": the screen opened next must not reload this build. A check still
 * running keeps reloading into a new build.
 */
export function cancelRouteRetry(): void {
  routeVisit += 1;
  if (!installed) return;
  installed.followUp = null;
  if (installed.check) installed.check.sameBuild = false;
}

export function enterRouteBoundary(): void {
  mountedBoundaries += 1;
  if (installed) installed.suspended = false;
}

export function leaveRouteBoundary(): void {
  cancelRouteRetry();
  mountedBoundaries = Math.max(0, mountedBoundaries - 1);
  if (installed && mountedBoundaries === 0) installed.suspended = true;
}
