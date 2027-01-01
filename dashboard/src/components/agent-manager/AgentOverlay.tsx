import { X } from "lucide-react";
import { Suspense, useLayoutEffect, useRef, type BaseSyntheticEvent, type ComponentType, type KeyboardEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { lazyRoute } from "../../app/staleChunkReload";
import { IconButton } from "../../kit/free/icon-button-clean";
import { CardBoundary } from "../common/CardBoundary";
import { Cap } from "../common/KitPrimitives";
import { lockBackground } from "../common/overlay/lockBackground";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import { SectionErrorRetry, SectionLoading } from "./AgentInfoCardSections";
import { AgentManagerStyles } from "./AgentManagerStyles";
import type { Translator } from "./types";

const FOCUSABLE =
  'a[href],button:not(:disabled),input:not(:disabled),select:not(:disabled),textarea:not(:disabled),[tabindex]:not([tabindex="-1"])';

export type AgentOverlayVariant = "sheet" | "drawer";

export type DetailPending = "loading" | "failed";

export function lazyAgentOverlay<P extends { tr: Translator; locale: string }>(load: () => Promise<{ default: ComponentType<P> }>) {
  const Content = lazyRoute(load);
  return function LazyAgentOverlay(props: P) {
    const { tr } = props;
    const position = "fixed top-4 left-1/2 z-[90] w-max max-w-[90vw] -translate-x-1/2";
    const loading = <div role="status" className={`${position} rounded-lg bg-(--bg-2) p-3 text-sm text-(--fg) shadow-md animate-[overlay-fade-in_150ms_ease-out_350ms_backwards]`}>
      {tr("불러오는 중…", "Loading…")}
    </div>;
    return createPortal(
      <CardBoundary name={tr("에이전트 창", "agent dialog")} isKo={props.locale.startsWith("ko")} className={position}>
        <Suspense fallback={loading}><Content {...props} /></Suspense>
      </CardBoundary>,
      document.body,
    );
  };
}

export function AgentDetailGate({ pending, tr, onRetry }: { pending?: DetailPending; tr: Translator; onRetry?: () => void }) {
  const loading = tr("에이전트 설정을 불러오는 중이에요.", "Loading the agent's settings…");
  return (
    <div className="flex min-h-40 flex-col gap-3">
      {pending === "failed" ? (
        <SectionErrorRetry
          message={tr("에이전트 설정을 불러오지 못했어요.", "Could not load the agent's settings.")}
          retryLabel={tr("다시 시도", "Retry")}
          onRetry={onRetry}
        />
      ) : (
        <>
          <Cap aria-hidden>{loading}</Cap>
          <SectionLoading label={loading} />
        </>
      )}
    </div>
  );
}

export function AgentOverlayClose({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <IconButton
      className="-mr-1.5! pointer-coarse:-mr-3.5!"
      icon={<X size={15} />}
      label={label}
      onClick={onClick}
    />
  );
}

interface AgentOverlayProps {
  variant: AgentOverlayVariant;
  ariaLabel?: string;
  ariaLabelledBy?: string;
  onClose: () => void;
  header: ReactNode;
  footer?: ReactNode;
  children: ReactNode;
  pending?: DetailPending;
  gate?: ReactNode;
  widthClassName?: string;
  as?: "div" | "form";
  onSubmit?: (event?: BaseSyntheticEvent) => void;
  testId?: string;
  flushBody?: boolean;
}

export function AgentOverlay({
  variant,
  ariaLabel,
  ariaLabelledBy,
  onClose,
  header,
  footer,
  children,
  pending,
  gate,
  widthClassName,
  as = "div",
  onSubmit,
  testId,
  flushBody = false,
}: AgentOverlayProps) {
  const isMobile = useIsMobile();
  const panelRef = useRef<HTMLElement | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  const openerRef = useRef<HTMLElement | null>(null);
  if (openerRef.current === null && typeof document !== "undefined") {
    openerRef.current = document.activeElement as HTMLElement | null;
  }

  useLayoutEffect(() => {
    const root = rootRef.current;
    if (!root) return undefined;
    const unlock = lockBackground(root);
    const opener = openerRef.current;
    return () => {
      unlock();
      if (opener?.isConnected && opener !== document.body) window.setTimeout(() => opener.focus({ preventScroll: true }), 0);
    };
  }, []);

  useLayoutEffect(() => {
    const target = panelRef.current?.querySelector<HTMLElement>("[data-autofocus]")
      ?? panelRef.current?.querySelector<HTMLElement>(FOCUSABLE)
      ?? panelRef.current;
    target?.focus({ preventScroll: true });
  }, [pending]);

  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.defaultPrevented) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeRef.current();
      return;
    }
    if (event.key !== "Tab" || !panelRef.current) return;
    const items = Array.from(panelRef.current.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
      (node) => node.getClientRects().length > 0,
    );
    if (!items.length) return;
    const first = items[0];
    const last = items[items.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  };

  const fullScreen = isMobile && variant === "drawer";
  const sheet = isMobile && variant === "sheet";
  const drawer = !isMobile && variant === "drawer";
  const Panel = as;
  const panelClass = [
    "agent-kit-scope relative flex w-full min-w-0 flex-col overflow-hidden bg-(--bg-2) text-(--fg) outline-none [overflow-wrap:anywhere] [word-break:keep-all]",
    fullScreen
      ? "h-full"
      : sheet
        ? "rounded-t-(--r-lg) border-t border-(--line) shadow-(--shadow-md) motion-safe:animate-overlay-sheet"
        : drawer
          ? `h-full border-l border-(--line) shadow-(--shadow-md) motion-safe:animate-overlay-drawer ${widthClassName ?? "max-w-[600px]"}`
          : `max-h-[min(90dvh,960px)] rounded-(--r-lg) border border-(--line) shadow-(--shadow-md) motion-safe:animate-overlay-card ${widthClassName ?? "sm:max-w-3xl"}`,
  ].join(" ");

  return createPortal(
    <div
      ref={rootRef}
      data-testid={testId}
      className={`fixed inset-0 z-[80] flex ${
        fullScreen
          ? "items-stretch"
          : sheet
            ? "items-end justify-center"
            : drawer
              ? "items-stretch justify-end"
              : "items-center justify-center p-6"
      } ${drawer ? "bg-[color-mix(in_oklch,black_18%,transparent)]" : "bg-[color-mix(in_oklch,black_45%,transparent)]"} motion-safe:animate-overlay-fade`}
      style={
        fullScreen
          ? { background: "var(--bg-2)" }
          : sheet
            ? { paddingTop: "calc(0.75rem + env(safe-area-inset-top))" }
            : undefined
      }
      onPointerDown={(event) => {
        if (event.target === event.currentTarget) closeRef.current();
      }}
    >
      <AgentManagerStyles />
      <Panel
        ref={panelRef as never}
        role="dialog"
        aria-modal="true"
        aria-label={ariaLabelledBy ? undefined : ariaLabel}
        aria-labelledby={ariaLabelledBy}
        tabIndex={-1}
        className={panelClass}
        onKeyDown={onKeyDown}
        onSubmit={onSubmit}
        style={
          fullScreen
            ? {
                paddingTop: "env(safe-area-inset-top)",
                paddingLeft: "env(safe-area-inset-left)",
                paddingRight: "env(safe-area-inset-right)",
              }
            : sheet
              ? { maxHeight: "100%", paddingLeft: "env(safe-area-inset-left)", paddingRight: "env(safe-area-inset-right)" }
              : undefined
        }
      >
        <div className="shrink-0 border-b border-(--line-soft) px-4 py-3 sm:px-5">{header}</div>
        <div
          className={`min-h-0 flex-1 overflow-y-auto overscroll-contain ${flushBody && !pending ? "" : "px-4 py-4 sm:px-5"}`}
          style={(!footer || pending) && (fullScreen || sheet) ? { paddingBottom: "max(1rem, env(safe-area-inset-bottom))" } : undefined}
        >
          {pending ? gate : children}
        </div>
        {footer && !pending ? (
          <div
            className="shrink-0 border-t border-(--line-soft) px-4 py-3 sm:px-5"
            style={fullScreen || sheet ? { paddingBottom: "max(0.75rem, env(safe-area-inset-bottom))" } : undefined}
          >
            {footer}
          </div>
        ) : null}
      </Panel>
    </div>,
    document.body,
  );
}
