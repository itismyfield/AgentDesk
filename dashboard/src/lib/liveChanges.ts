import { useEffect } from "react";
import type { DashboardChangedPayload, WSEvent } from "../types";
import { pollWhileVisible } from "./pollWhileVisible";

const RECHECK = "adk-live-recheck";
const OFFLINE_RECHECK_MS = 60_000;
export const FAILED_READ_RETRY_MS = 60_000;

export type LiveSignal = { kind: "changed"; change: DashboardChangedPayload } | { kind: "resync" } | { kind: "recheck" };

export function onLiveSignal(listener: (signal: LiveSignal) => void): () => void {
  const onEvent = (event: Event) => {
    const { type, payload } = (event as CustomEvent<WSEvent>).detail;
    if (type === "dashboard_resync") listener({ kind: "resync" });
    if (type === "dashboard_changed" && payload) listener({ kind: "changed", change: payload as DashboardChangedPayload });
  };
  const onRecheck = () => listener({ kind: "recheck" });
  window.addEventListener("pcd-ws-event", onEvent);
  window.addEventListener("pcd-ws-reconnected", onRecheck);
  window.addEventListener(RECHECK, onRecheck);
  return () => {
    window.removeEventListener("pcd-ws-event", onEvent);
    window.removeEventListener("pcd-ws-reconnected", onRecheck);
    window.removeEventListener(RECHECK, onRecheck);
  };
}

export function useOfflineRecheck(wsConnected: boolean) {
  useEffect(() => (wsConnected ? undefined : pollWhileVisible(() => window.dispatchEvent(new Event(RECHECK)), OFFLINE_RECHECK_MS)), [wsConnected]);
}

export interface Paced {
  request: (delayMs?: number) => void;
  cancel: () => void;
}

export function paced(run: () => void, gapMs: number, ranAt = Number.NEGATIVE_INFINITY): Paced {
  let last = ranAt;
  let timer: number | undefined;
  return {
    request: (delayMs = 0) => {
      if (timer !== undefined) return;
      timer = window.setTimeout(() => {
        timer = undefined;
        last = Date.now();
        run();
      }, Math.max(delayMs, last + gapMs - Date.now()));
    },
    cancel: () => {
      window.clearTimeout(timer);
      timer = undefined;
    },
  };
}
