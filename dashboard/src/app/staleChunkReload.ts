import { createElement, lazy, type ComponentProps, type ComponentType, type LazyExoticComponent } from "react";

const RELOADED_TO_KEY = "agentdesk.stale-chunk-reloaded-to";
const ENTRY_SCRIPT = 'script[type="module"][src]';
export const RETRY_MS = 2_000;
export const MAX_ATTEMPTS = 15;

function entryUrl(doc: Document, base: string): string | null {
  const src = doc.querySelector(ENTRY_SCRIPT)?.getAttribute("src");
  return src ? new URL(src, base).href : null;
}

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
interface FollowUp {
  sameBuild: boolean;
  onlyAfterSameBuild: boolean;
}
type Outcome = "reloaded" | "same_build" | "stopped";
let installed: Page | null = null;
let mountedBoundaries = 0;
let routeVisit = 0;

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
let retrying = false;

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

export function retryFailedRoutes(): () => void {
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
