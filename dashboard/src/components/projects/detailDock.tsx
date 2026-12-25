import { useId, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type RefObject } from "react";
import { createPortal } from "react-dom";
import { useIsMobile } from "../common/overlay/useBreakpoint";

const DOCK_GAP = 16;

interface DockFrame { portal: HTMLElement; top: number; bottom: number; right: number; width: number; pad: number }

function scrollParent(node: HTMLElement): HTMLElement | null {
  for (let element = node.parentElement; element; element = element.parentElement) {
    const { overflowY } = getComputedStyle(element);
    if (overflowY === "auto" || overflowY === "scroll") return element;
  }
  return null;
}

/** Where the detail pane sits on wide viewports: pinned to the right of the page's scroll area, from the list's top
 * (or the area's top once scrolled) to its bottom, with the list padded clear of it. */
function useDockFrame(
  root: RefObject<HTMLElement | null>,
  enabled: boolean,
  minContentWidth = 520,
): { frame: DockFrame | null; measuredNarrow: boolean } {
  const [state, setState] = useState<{ frame: DockFrame | null; measuredNarrow: boolean }>({
    frame: null,
    measuredNarrow: false,
  });
  useLayoutEffect(() => {
    const node = root.current;
    if (!enabled || !node) {
      setState((current) =>
        current.frame === null && !current.measuredNarrow ? current : { frame: null, measuredNarrow: false },
      );
      return;
    }
    const scroller = scrollParent(node);
    let raf = 0;
    const measure = () => {
      raf = 0;
      const area = scroller?.getBoundingClientRect();
      const clientRight =
        scroller && area
          ? area.left + scroller.clientLeft + scroller.clientWidth
          : document.documentElement.clientWidth || window.innerWidth;
      const box = node.getBoundingClientRect();
      const width = Math.round(Math.min(480, Math.max(340, window.innerWidth * 0.3)));
      if (box.width > 0 && (clientRight - width - DOCK_GAP) - box.left < minContentWidth) {
        setState((current) =>
          current.frame === null && current.measuredNarrow ? current : { frame: null, measuredNarrow: true },
        );
        return;
      }
      const next: DockFrame = {
        portal: scroller ?? document.body,
        top: Math.max(area?.top ?? 0, box.top),
        bottom: area ? Math.max(0, window.innerHeight - area.bottom) : 0,
        right: Math.max(0, window.innerWidth - clientRight),
        width,
        pad: Math.max(0, Math.round(box.right - (clientRight - width) + DOCK_GAP)),
      };
      setState((current) =>
        !current.measuredNarrow &&
        current.frame &&
        (Object.keys(next) as Array<keyof DockFrame>).every((key) => current.frame![key] === next[key])
          ? current
          : { frame: next, measuredNarrow: false },
      );
    };
    const schedule = () => { if (!raf) raf = requestAnimationFrame(measure); };
    measure();
    scroller?.addEventListener("scroll", schedule, { passive: true });
    window.addEventListener("resize", schedule);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(schedule);
    observer?.observe(node);
    if (scroller) observer?.observe(scroller);
    return () => {
      if (raf) cancelAnimationFrame(raf);
      scroller?.removeEventListener("scroll", schedule);
      window.removeEventListener("resize", schedule);
      observer?.disconnect();
    };
  }, [root, enabled, minContentWidth]);
  return state;
}

/** Wide viewports dock the detail in a pane beside the list (put `dock` in DrawerDockContext); medium viewports fall back
 * to a slide-over Drawer when docking would squeeze content below `minContentWidth`, and phones open a bottom sheet. */
export function useDetailDock(minContentWidth = 520) {
  const docked = !useIsMobile();
  const root = useRef<HTMLDivElement>(null);
  const { frame: measuredFrame, measuredNarrow } = useDockFrame(root, docked, minContentWidth);
  const [host, setHost] = useState<HTMLElement | null>(null);
  const canDock = docked && !measuredNarrow;
  const frame = canDock ? measuredFrame : null;
  const dock = useMemo(() => (canDock ? { host } : null), [canDock, host]);
  const id = useId();
  const rootStyle: CSSProperties | undefined = frame ? { paddingRight: frame.pad } : undefined;
  return { root, rootStyle, frame, dock, id, setHost };
}

export function DetailDockPane({ dock, label }: { dock: ReturnType<typeof useDetailDock>; label: string }) {
  const { frame, id, setHost } = dock;
  return frame && createPortal(<aside ref={setHost} id={id} aria-label={label}
    className="fixed z-10 flex flex-col overflow-hidden border-l border-[var(--line-soft)] bg-[var(--bg-1)] shadow-[var(--shadow-sm)]"
    style={{ top: frame.top, bottom: frame.bottom, right: frame.right, width: frame.width }} />, frame.portal);
}
