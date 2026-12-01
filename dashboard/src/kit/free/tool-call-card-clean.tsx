// Adapted from affectUI (https://github.com/flohoeller/affectui @ f83f008), MIT License, Copyright (c) 2026 Florian Höller (adfects). See LICENSE.affectui.
// Changes: isolated slug styles; container-based wrapping for Korean/long tool names; 44px coarse-pointer controls; safe multi-hour/day elapsed formatting; AgentDesk demos with working retries.
"use client";

import {
  Children,
  isValidElement,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
} from "react";

/*
 * Tool Call Card (Clean) – one tool call of an AI agent, in a single self-contained file.
 * Clean style: one white card with hairline shadows, no tile and no tray. The header row holds the
 * tool's icon, its name in mono, a short summary and the status: a blue spinner with a live timer,
 * a blue check with the duration, or a red "Failed". Click it open to see the arguments and the
 * result as highlighted JSON on a faint panel, each with a small white copy button; long blocks are
 * capped with a fade and "Show all". Errors show the message and a white Retry button.
 * ToolCallGroup folds several cards into one quiet line: "Used 3 tools · 2.4s".
 * The styles are injected below, so no extra files are needed.
 */

export type ToolCallStatus = "running" | "success" | "error";

export type ToolCallCardProps = {
  /** Tool name as the agent calls it, shown in mono – e.g. "search_web" */
  name: string;
  /** Short human summary – e.g. "Searched the web for 'CRM pricing 2026'" */
  summary?: ReactNode;
  /** Icon in the tile on the left – defaults to a wrench */
  icon?: ReactNode;
  status: ToolCallStatus;
  /** Arguments the tool was called with – objects are pretty-printed, JSON strings parsed */
  args?: unknown;
  /** What the tool returned – objects are pretty-printed, JSON strings parsed, other text shown as is */
  result?: unknown;
  /** Error message, shown when status is "error" */
  error?: string;
  /** When the call started (ms since epoch, e.g. Date.now()) – the live timer counts from here */
  startedAt?: number;
  /** Final duration in ms – otherwise measured while the card shows "running" */
  duration?: number;
  /** Start expanded (uncontrolled) */
  defaultOpen?: boolean;
  /** Expanded state (controlled) */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /** Opens the card when the call fails and closes it again on the next run, unless someone toggled it */
  openOnError?: boolean;
  /** Shows a Retry button next to the error */
  onRetry?: () => void;
  /** Height in px after which arguments and result are capped with a fade and "Show all" */
  maxCodeHeight?: number;
  className?: string;
};

export type ToolCallGroupProps = {
  /** ToolCallCard elements – the group reads their name, icon, status and duration */
  children: ReactNode;
  /** Label once all calls are done – defaults to "Used 3 tools" */
  label?: string;
  /** Label while any call is running */
  runningLabel?: string;
  /** Total duration in ms – otherwise the sum of the cards' durations, or the time measured while running */
  duration?: number;
  defaultOpen?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  className?: string;
};

/* ---------- Card ---------- */

export function ToolCallCard({
  name,
  summary,
  icon,
  status,
  args,
  result,
  error,
  startedAt,
  duration,
  defaultOpen = false,
  open: openProp,
  onOpenChange,
  openOnError = true,
  onRetry,
  maxCodeHeight = 220,
  className,
}: ToolCallCardProps) {
  const id = useId();
  const [openState, setOpenState] = useState(defaultOpen);
  const open = openProp ?? openState;
  const setOpen = (next: boolean) => {
    if (openProp === undefined) setOpenState(next);
    onOpenChange?.(next);
  };

  // Open on failure, close again on the next run – only while nobody has toggled it by hand
  const [prevStatus, setPrevStatus] = useState(status);
  const [autoOpened, setAutoOpened] = useState(false);
  if (status !== prevStatus) {
    setPrevStatus(status);
    if (openProp === undefined && openOnError) {
      if (status === "error" && !openState) {
        setOpenState(true);
        setAutoOpened(true);
      } else if (prevStatus === "error" && autoOpened) {
        setOpenState(false);
        setAutoOpened(false);
      }
    }
  }

  const safeDuration = typeof duration === "number" && Number.isFinite(duration) ? Math.max(0, duration) : undefined;
  const measured = useStopwatch(status === "running", startedAt, false);
  const ms = status === "running" ? (measured ?? 0) : (safeDuration ?? measured);

  const announce =
    status === "running" ? `${name} running` : status === "success" ? `${name} finished` : `${name} failed${error ? `: ${error}` : ""}`;

  return (
    <div
      className={["aui-tool-call-card-clean", className].filter(Boolean).join(" ")}
      data-status={status}
      data-open={open || undefined}
    >
      {/* React 19 hoists this into <head> once, no matter how many cards render */}
      <style href="aui-tool-call-card-clean" precedence="default">
        {css}
      </style>
      <span className="aui-tool-call-card-clean-sr" role="status" aria-live="polite">
        {announce}
      </span>

      <button
        type="button"
        className="aui-tool-call-card-clean__head"
        aria-expanded={open}
        aria-controls={`${id}-body`}
        onClick={() => {
          setAutoOpened(false);
          setOpen(!open);
        }}
      >
        <span className="aui-tool-call-card-clean__icon" aria-hidden="true">
          {icon ?? <WrenchIcon />}
        </span>
        <span className="aui-tool-call-card-clean__main">
          <code className="aui-tool-call-card-clean__name" title={name}>{name}</code>
          {summary != null && (
            <span className="aui-tool-call-card-clean__summary" title={typeof summary === "string" ? summary : undefined}>
              {summary}
            </span>
          )}
        </span>
        <span className="aui-tool-call-card-clean__status" key={status}>
          {status === "running" && <Spinner />}
          {status === "success" && (
            <svg className="aui-tool-call-card-clean__ok" viewBox="0 0 16 16" aria-hidden="true">
              <circle cx="8" cy="8" r="7" />
              <path d="M5.1 8.2 7.1 10.1 10.9 6" pathLength={1} />
            </svg>
          )}
          {status === "error" && <ErrorIcon />}
          <span className="aui-tool-call-card-clean__time">
            {status === "error" ? "Failed" : ms != null ? formatMs(ms, status === "running") : null}
          </span>
        </span>
        <Chevron />
      </button>

      <div className="aui-tool-call-card-clean__body" id={`${id}-body`} inert={!open}>
        <div className="aui-tool-call-card-clean__clip">
          <div className="aui-tool-call-card-clean__sections">
            {status === "error" && (
              <div className="aui-tool-call-card-clean__error">
                <ErrorIcon />
                <p className="aui-tool-call-card-clean__error-text">{error ?? "The tool call failed."}</p>
                {onRetry && (
                  <button type="button" className="aui-tool-call-card-clean__retry" onClick={onRetry}>
                    <svg viewBox="0 0 16 16" aria-hidden="true">
                      <path d="M2.75 8a5.25 5.25 0 1 0 1.6-3.77" />
                      <path d="M2.5 2.5v2.75h2.75" />
                    </svg>
                    Retry
                  </button>
                )}
              </div>
            )}
            {args !== undefined && <CodeSection label="Arguments" value={args} cap={maxCodeHeight} />}
            {result !== undefined ? (
              <CodeSection label="Result" value={result} cap={maxCodeHeight} />
            ) : status === "running" ? (
              <div className="aui-tool-call-card-clean__section">
                <div className="aui-tool-call-card-clean__section-head">
                  <span className="aui-tool-call-card-clean__label">Result</span>
                </div>
                <p className="aui-tool-call-card-clean__pending">Waiting for result…</p>
              </div>
            ) : null}
            {args === undefined && result === undefined && status === "success" && (
              <p className="aui-tool-call-card-clean__pending">No arguments or result.</p>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

/* ---------- Group ---------- */

export function ToolCallGroup({
  children,
  label,
  runningLabel = "Using tools…",
  duration,
  defaultOpen = false,
  open: openProp,
  onOpenChange,
  className,
}: ToolCallGroupProps) {
  const id = useId();
  const [openState, setOpenState] = useState(defaultOpen);
  const open = openProp ?? openState;

  // Read the cards' props to summarise them in the header
  const calls = Children.toArray(children)
    .filter(isValidElement)
    .map((c) => (c as ReactElement<Partial<ToolCallCardProps>>).props);
  const running = calls.some((c) => c.status === "running");
  const failed = calls.filter((c) => c.status === "error").length;

  // Time spent with tools running, added up across stretches (e.g. a pause before a retry)
  const since = calls.reduce<number | undefined>(
    (min, c) =>
      c.status === "running" && typeof c.startedAt === "number" && Number.isFinite(c.startedAt) && (min == null || c.startedAt < min)
        ? c.startedAt
        : min,
    undefined,
  );
  const measured = useStopwatch(running, since, true);
  const safeDuration = typeof duration === "number" && Number.isFinite(duration) ? Math.max(0, duration) : undefined;
  const sum =
    calls.length && calls.every((c) => typeof c.duration === "number" && Number.isFinite(c.duration))
      ? calls.reduce((t, c) => t + Math.max(0, c.duration ?? 0), 0)
      : null;
  const ms = running ? measured : (safeDuration ?? sum ?? measured);

  const count = `Used ${calls.length} ${calls.length === 1 ? "tool" : "tools"}`;
  const title = running ? runningLabel : (label ?? count);
  const icons = calls.slice(-3);

  return (
    <div
      className={["aui-tool-call-card-clean-group", className].filter(Boolean).join(" ")}
      data-running={running || undefined}
      data-open={open || undefined}
    >
      <style href="aui-tool-call-card-clean" precedence="default">
        {css}
      </style>
      <span className="aui-tool-call-card-clean-sr" role="status" aria-live="polite">
        {running ? runningLabel : `${count}${failed ? `, ${failed} failed` : ""}`}
      </span>

      <button
        type="button"
        className="aui-tool-call-card-clean-group__head"
        aria-expanded={open}
        aria-controls={`${id}-list`}
        onClick={() => {
          if (openProp === undefined) setOpenState(!open);
          onOpenChange?.(!open);
        }}
      >
        <span className="aui-tool-call-card-clean-group__stack" aria-hidden="true">
          {icons.map((c, i) => (
            <span className="aui-tool-call-card-clean__icon" key={calls.length - icons.length + i}>
              {c.icon ?? <WrenchIcon />}
            </span>
          ))}
        </span>
        <span className="aui-tool-call-card-clean-group__title" key={running ? "busy" : "done"}>
          <span className={running ? "aui-tool-call-card-clean-group__label aui-tool-call-card-clean__shine" : "aui-tool-call-card-clean-group__label"} data-text={title}>
            {title}
          </span>
          {!running && failed > 0 && <span className="aui-tool-call-card-clean-group__failed">· {failed} failed</span>}
          {ms != null && <span className="aui-tool-call-card-clean-group__time">· {formatMs(ms, running)}</span>}
        </span>
        <Chevron />
      </button>

      <div className="aui-tool-call-card-clean__body" id={`${id}-list`} inert={!open}>
        <div className="aui-tool-call-card-clean__clip">
          <div className="aui-tool-call-card-clean-group__list">{children}</div>
        </div>
      </div>
    </div>
  );
}

/* ---------- Pieces ---------- */

function CodeSection({ label, value, cap }: { label: string; value: unknown; cap: number }) {
  const { text, json } = toText(value);
  const pre = useRef<HTMLPreElement>(null);
  const [full, setFull] = useState(false);
  const [height, setHeight] = useState(0);

  // Natural height of the block – decides whether it needs the cap and how far "Show all" opens
  useLayoutEffect(() => {
    const el = pre.current;
    const inner = el?.firstElementChild;
    if (!el || !inner) return;
    const measure = () => setHeight(el.scrollHeight);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(inner);
    return () => ro.disconnect();
  }, [text]);

  const capped = height > cap + 24;

  return (
    <div className="aui-tool-call-card-clean__section">
      <div className="aui-tool-call-card-clean__section-head">
        <span className="aui-tool-call-card-clean__label">{label}</span>
        <CopyButton text={text} label={label.toLowerCase()} />
      </div>
      <pre
        ref={pre}
        className="aui-tool-call-card-clean__code"
        data-capped={(capped && !full) || undefined}
        style={capped ? { maxHeight: full ? height : cap } : undefined}
      >
        <code>{json ? highlight(text) : text}</code>
      </pre>
      {capped && (
        <button type="button" className="aui-tool-call-card-clean__more" aria-expanded={full} onClick={() => setFull(!full)}>
          {full ? "Show less" : "Show all"}
        </button>
      )}
    </div>
  );
}

function CopyButton({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(false), 1400);
    return () => window.clearTimeout(t);
  }, [copied]);

  return (
    <button
      type="button"
      className="aui-tool-call-card-clean__copy"
      data-copied={copied || undefined}
      aria-label={copied ? "Copied" : `Copy ${label}`}
      title={copied ? "Copied" : `Copy ${label}`}
      onClick={() => copyText(text).then((ok) => ok && setCopied(true))}
    >
      <svg className="aui-tool-call-card-clean__copy-icon" viewBox="0 0 16 16" aria-hidden="true">
        <rect x="5.5" y="5.5" width="8.5" height="8.5" rx="2" />
        <path d="M10.5 3.75v-.25A1.5 1.5 0 0 0 9 2H3.5A1.5 1.5 0 0 0 2 3.5V9a1.5 1.5 0 0 0 1.5 1.5h.25" />
      </svg>
      <svg className="aui-tool-call-card-clean__copy-done" viewBox="0 0 16 16" aria-hidden="true">
        <path d="M3.5 8.4 6.6 11.3 12.5 4.9" pathLength={1} />
      </svg>
    </button>
  );
}

function Spinner() {
  return (
    <svg className="aui-tool-call-card-clean__spinner" viewBox="0 0 16 16" aria-hidden="true">
      <circle cx="8" cy="8" r="6" />
      <path d="M8 2a6 6 0 0 1 6 6" />
    </svg>
  );
}

function ErrorIcon() {
  return (
    <svg className="aui-tool-call-card-clean__err" viewBox="0 0 16 16" aria-hidden="true">
      <circle cx="8" cy="8" r="7" />
      <path d="M8 4.9v3.5M8 10.9v.1" />
    </svg>
  );
}

function Chevron() {
  return (
    <svg className="aui-tool-call-card-clean__chevron" viewBox="0 0 12 12" aria-hidden="true">
      <path d="M3.5 5.25 6 7.75l2.5-2.5" />
    </svg>
  );
}

function WrenchIcon() {
  return (
    <svg viewBox="0 0 16 16">
      <path d="M10.2 2.4a3.5 3.5 0 0 0-4.3 4.6L2.6 10.3a1.4 1.4 0 0 0 2 2L7.9 9a3.5 3.5 0 0 0 4.6-4.3l-2 2-1.6-.4-.4-1.6 1.7-2.3Z" />
    </svg>
  );
}

/* ---------- Helpers ---------- */

/** Live ms while running, the final value after. accumulate = add up several running stretches. */
function useStopwatch(running: boolean, startedAt: number | undefined, accumulate: boolean) {
  const start = useRef<number | null>(null);
  const base = useRef(0);
  const [ms, setMs] = useState<number | null>(null);
  useEffect(() => {
    if (!running) {
      if (start.current !== null) {
        base.current += Math.max(0, Date.now() - start.current);
        start.current = null;
        setMs(base.current);
      }
      return;
    }
    if (!accumulate) base.current = 0;
    const now = Date.now();
    start.current = typeof startedAt === "number" && Number.isFinite(startedAt) ? Math.min(startedAt, now) : now;
    const tick = () => setMs(Math.max(0, base.current + Date.now() - (start.current ?? Date.now())));
    tick();
    const t = window.setInterval(tick, 100);
    return () => window.clearInterval(t);
  }, [running, startedAt, accumulate]);
  return ms;
}

/** 0.4s, 12.3s, 2m 05s, 3h 12m, 2d 4h – the live timer always shows tenths below a minute */
export function formatMs(rawMs: number, live = false) {
  const ms = Number.isFinite(rawMs) ? Math.max(0, rawMs) : 0;
  if (!live && ms < 1000) return `${Math.max(1, Math.round(ms))}ms`;
  if (ms < 60_000) return `${(Math.floor(ms / 100) / 10).toFixed(1)}s`;
  const s = Math.floor(ms / 1000);
  if (s < 3600) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`;
  const h = Math.floor(s / 3600);
  if (h < 24) return `${h}h ${String(Math.floor(s / 60) % 60).padStart(2, "0")}m`;
  return `${Math.floor(h / 24)}d ${h % 24}h`;
}

function toText(value: unknown): { text: string; json: boolean } {
  if (typeof value === "string") {
    const t = value.trim();
    if (t.startsWith("{") || t.startsWith("[")) {
      try {
        return { text: JSON.stringify(JSON.parse(t), null, 2), json: true };
      } catch {
        /* not JSON – shown as plain text */
      }
    }
    return { text: value, json: false };
  }
  try {
    const s = JSON.stringify(value, null, 2);
    return s === undefined ? { text: String(value), json: false } : { text: s, json: true };
  } catch {
    return { text: String(value), json: false };
  }
}

// Strings (keys when followed by a colon), literals and numbers – everything else stays punctuation
const TOKEN = /("(?:[^"\\]|\\.)*")(\s*:)?|\b(?:true|false|null)\b|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g;

function highlight(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  const re = new RegExp(TOKEN.source, "g");
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push(text.slice(last, m.index));
    if (m[1] && m[2]) {
      out.push(
        <span key={m.index} className="aui-tool-call-card-clean__t-key">
          {m[1]}
        </span>,
        m[2],
      );
    } else {
      const kind = m[1] ? "str" : /^[tfn]/.test(m[0]) ? "lit" : "num";
      out.push(
        <span key={m.index} className={`aui-tool-call-card-clean__t-${kind}`}>
          {m[0]}
        </span>,
      );
    }
    last = m.index + m[0].length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // Older browsers and non-secure contexts
    const area = document.createElement("textarea");
    area.value = text;
    area.style.cssText = "position:fixed;opacity:0";
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand("copy");
    area.remove();
    return ok;
  }
}

const css = /* css */ `
/* Colors and motion as variables – override them on .aui-tool-call-card-clean / .aui-tool-call-card-clean-group */
.aui-tool-call-card-clean,
.aui-tool-call-card-clean-group {
  --aui-tool-call-card-clean-card: var(--aui-th-card, #ffffff);
  --aui-tool-call-card-clean-strong: var(--aui-fg, #000000);
  --aui-tool-call-card-clean-ink: var(--aui-fg, rgba(0, 0, 0, 0.88));
  --aui-tool-call-card-clean-text: var(--aui-fg, rgba(0, 0, 0, 0.61));
  --aui-tool-call-card-clean-muted: var(--aui-fg-muted, rgba(0, 0, 0, 0.45));
  --aui-tool-call-card-clean-faint: var(--aui-fg-faint, rgba(0, 0, 0, 0.27));
  --aui-tool-call-card-clean-icon: var(--aui-fg-muted, rgba(0, 0, 0, 0.447));
  --aui-tool-call-card-clean-line: var(--aui-line, rgba(0, 0, 0, 0.06));
  --aui-tool-call-card-clean-wash: rgba(0, 0, 0, 0.03);
  --aui-tool-call-card-clean-wash-big: rgba(0, 0, 0, 0.015);
  /* The code panel: a 2% black frame, kept opaque so the fade of capped blocks can end on it */
  --aui-tool-call-card-clean-code: #fafafa;
  --aui-tool-call-card-clean-accent: var(--aui-accent, rgba(0, 96, 226, 0.765));
  --aui-tool-call-card-clean-red: #d93a2b;
  --aui-tool-call-card-clean-red-bg: rgba(217, 58, 43, 0.04);
  --aui-tool-call-card-clean-red-line: var(--aui-line, rgba(217, 58, 43, 0.14));
  --aui-tool-call-card-clean-key: rgba(0, 0, 0, 0.88);
  --aui-tool-call-card-clean-str: rgba(0, 123, 172, 0.9);
  --aui-tool-call-card-clean-num: #b25b0c;
  --aui-tool-call-card-clean-lit: #5b5bd6;
  --aui-tool-call-card-clean-shine: rgba(255, 255, 255, 0.82);
  /* Strokes are shadows: a 0.5px hairline plus a soft lift */
  --aui-tool-call-card-clean-shadow: 0 0 0 0.5px rgba(0, 0, 0, 0.06), 0 1px 1px -1px rgba(0, 0, 0, 0.1), 0 1px 2px 0 rgba(0, 0, 0, 0.05);
  --aui-tool-call-card-clean-focus: var(--aui-th-focus, rgba(0, 96, 226, 0.35));
  --aui-tool-call-card-clean-ease: cubic-bezier(0.22, 1, 0.36, 1);
  --aui-tool-call-card-clean-mono: ui-monospace, "SF Mono", Menlo, monospace;
  box-sizing: border-box;
  container-type: inline-size;
  width: 100%;
  max-width: 100%;
  min-width: 0;
  word-break: keep-all;
  overflow-wrap: anywhere;
  color: var(--aui-tool-call-card-clean-ink);
  font-family: "Inter", "InterVariable", ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
  font-size: 13px;
  line-height: 20px;
  font-weight: 400;
  -webkit-font-smoothing: antialiased;
}
.aui-tool-call-card-clean *,
.aui-tool-call-card-clean-group * { box-sizing: border-box; }

.aui-tool-call-card-clean {
  position: relative;
  border-radius: 10px;
  background: var(--aui-tool-call-card-clean-card);
  box-shadow: var(--aui-tool-call-card-clean-shadow);
}
.aui-tool-call-card-clean-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}

/* Header row: icon, name + summary, status, chevron – everything truncates before it overflows */
.aui-tool-call-card-clean__head {
  all: unset;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  min-height: 44px;
  padding: 0 14px;
  border-radius: 10px;
  cursor: pointer;
  transition: background-color 160ms ease, border-radius 0ms linear 380ms;
}
.aui-tool-call-card-clean[data-open] .aui-tool-call-card-clean__head {
  border-radius: 10px 10px 0 0;
  transition: background-color 160ms ease;
}
.aui-tool-call-card-clean__head:focus-visible,
.aui-tool-call-card-clean-group__head:focus-visible,
.aui-tool-call-card-clean__copy:focus-visible,
.aui-tool-call-card-clean__more:focus-visible,
.aui-tool-call-card-clean__retry:focus-visible {
  outline: 2px solid var(--aui-tool-call-card-clean-focus);
  outline-offset: 1px;
}
@media (hover: hover) {
  .aui-tool-call-card-clean__head:hover { background: var(--aui-tool-call-card-clean-wash-big); }
  .aui-tool-call-card-clean__head:hover .aui-tool-call-card-clean__chevron { stroke: var(--aui-tool-call-card-clean-ink); }
  .aui-tool-call-card-clean-group__head:hover { background: var(--aui-tool-call-card-clean-wash); color: var(--aui-tool-call-card-clean-ink); }
  .aui-tool-call-card-clean__copy:hover { background: var(--aui-tool-call-card-clean-wash-big); color: var(--aui-tool-call-card-clean-ink); }
  .aui-tool-call-card-clean__more:hover { color: var(--aui-tool-call-card-clean-ink); }
  .aui-tool-call-card-clean__retry:hover { background: var(--aui-tool-call-card-clean-wash-big); }
}

/* The tool's icon: a plain 16px glyph, no tile */
.aui-tool-call-card-clean__icon {
  display: grid;
  place-items: center;
  flex: none;
  width: 16px;
  height: 16px;
  color: var(--aui-tool-call-card-clean-icon);
}
.aui-tool-call-card-clean__icon > svg { width: 16px; height: 16px; fill: none; stroke: currentColor; stroke-width: 1.4; stroke-linecap: round; stroke-linejoin: round; }

.aui-tool-call-card-clean__main {
  display: flex;
  align-items: baseline;
  gap: 8px;
  flex: 1;
  min-width: 0;
}
.aui-tool-call-card-clean__name {
  flex: 0 1 auto;
  max-width: 55%;
  overflow: hidden;
  color: var(--aui-tool-call-card-clean-strong);
  font-family: var(--aui-tool-call-card-clean-mono);
  font-size: 12px;
  font-weight: 500;
  letter-spacing: 0;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.aui-tool-call-card-clean__summary {
  flex: 1 1 0;
  min-width: 0;
  overflow: hidden;
  color: var(--aui-tool-call-card-clean-text);
  text-overflow: ellipsis;
  white-space: nowrap;
}

.aui-tool-call-card-clean__status {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex: none;
  color: var(--aui-tool-call-card-clean-muted);
  font-size: 12px;
  line-height: 16px;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
  animation: aui-tool-call-card-clean-in 360ms var(--aui-tool-call-card-clean-ease) both;
}
.aui-tool-call-card-clean[data-status="error"] .aui-tool-call-card-clean__status { color: var(--aui-tool-call-card-clean-red); font-weight: 500; }
.aui-tool-call-card-clean__status > svg { width: 14px; height: 14px; flex: none; fill: none; stroke-linecap: round; stroke-linejoin: round; }
.aui-tool-call-card-clean__spinner circle { stroke: var(--aui-tool-call-card-clean-line); stroke-width: 1.6; }
.aui-tool-call-card-clean__spinner path { stroke: var(--aui-tool-call-card-clean-accent); stroke-width: 1.6; }
.aui-tool-call-card-clean__spinner { animation: aui-tool-call-card-clean-spin 800ms linear infinite; }
/* Done: a solid blue dot whose white check draws itself */
.aui-tool-call-card-clean__ok { animation: aui-tool-call-card-clean-pop 460ms cubic-bezier(0.34, 1.56, 0.64, 1) both; }
.aui-tool-call-card-clean__ok circle { fill: var(--aui-tool-call-card-clean-accent); }
.aui-tool-call-card-clean__ok path { stroke: #fff; stroke-width: 1.5; stroke-dasharray: 1; stroke-dashoffset: 1; animation: aui-tool-call-card-clean-draw 360ms var(--aui-tool-call-card-clean-ease) 160ms forwards; }
.aui-tool-call-card-clean__err circle { fill: var(--aui-tool-call-card-clean-red); }
.aui-tool-call-card-clean__err path { stroke: #fff; stroke-width: 1.6; stroke-linecap: round; }

.aui-tool-call-card-clean__chevron {
  flex: none;
  width: 12px;
  height: 12px;
  fill: none;
  stroke: var(--aui-tool-call-card-clean-icon);
  stroke-width: 1.2;
  stroke-linecap: round;
  stroke-linejoin: round;
  transition: transform 360ms var(--aui-tool-call-card-clean-ease), stroke 160ms ease;
}
.aui-tool-call-card-clean[data-open] > .aui-tool-call-card-clean__head .aui-tool-call-card-clean__chevron,
.aui-tool-call-card-clean-group[data-open] > .aui-tool-call-card-clean-group__head .aui-tool-call-card-clean__chevron { transform: rotate(180deg); }

/* Body: grows from 0fr to 1fr, so the height animates without measuring */
.aui-tool-call-card-clean__body {
  display: grid;
  grid-template-rows: 0fr;
  opacity: 0;
  transition: grid-template-rows 380ms var(--aui-tool-call-card-clean-ease), opacity 240ms ease;
}
.aui-tool-call-card-clean[data-open] > .aui-tool-call-card-clean__body,
.aui-tool-call-card-clean-group[data-open] > .aui-tool-call-card-clean__body {
  grid-template-rows: 1fr;
  opacity: 1;
}
.aui-tool-call-card-clean__clip { min-height: 0; overflow: hidden; }
.aui-tool-call-card-clean__sections {
  display: grid;
  gap: 14px;
  padding: 12px 14px 14px;
  border-top: 0.5px solid var(--aui-tool-call-card-clean-line);
}

.aui-tool-call-card-clean__section { display: grid; gap: 6px; min-width: 0; }
.aui-tool-call-card-clean__section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-height: 28px;
}
/* Tiny uppercase labels: "ARGUMENTS", "RESULT" */
.aui-tool-call-card-clean__label {
  color: var(--aui-tool-call-card-clean-muted);
  font-size: 10px;
  line-height: 16px;
  font-weight: 500;
  letter-spacing: 0.5px;
  text-transform: uppercase;
}
.aui-tool-call-card-clean__pending { margin: 0; color: var(--aui-tool-call-card-clean-muted); font-size: 12px; line-height: 16px; }

/* Copy: a small white icon button with the card's hairline */
.aui-tool-call-card-clean__copy {
  all: unset;
  position: relative;
  display: grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border-radius: 6px;
  background: var(--aui-tool-call-card-clean-card);
  box-shadow: var(--aui-tool-call-card-clean-shadow);
  color: var(--aui-tool-call-card-clean-icon);
  cursor: pointer;
  transition: background-color 160ms ease, color 160ms ease;
}
.aui-tool-call-card-clean__copy svg {
  position: absolute;
  width: 16px;
  height: 16px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.4;
  stroke-linecap: round;
  stroke-linejoin: round;
  transition: opacity 200ms ease, transform 320ms var(--aui-tool-call-card-clean-ease), filter 200ms ease;
}
.aui-tool-call-card-clean__copy-icon rect { fill: currentColor; stroke: none; }
.aui-tool-call-card-clean__copy-done { opacity: 0; transform: scale(0.6); filter: blur(2px); stroke-width: 1.7; }
.aui-tool-call-card-clean__copy[data-copied] { color: var(--aui-tool-call-card-clean-accent); }
.aui-tool-call-card-clean__copy[data-copied] .aui-tool-call-card-clean__copy-icon { opacity: 0; transform: scale(0.6); filter: blur(2px); }
.aui-tool-call-card-clean__copy[data-copied] .aui-tool-call-card-clean__copy-done { opacity: 1; transform: none; filter: none; }

/* Code: a faint panel with a 0.5px frame; wraps instead of scrolling sideways, capped blocks fade out */
.aui-tool-call-card-clean__code {
  position: relative;
  margin: 0;
  padding: 10px 12px;
  overflow: hidden;
  border-radius: 8px;
  background: var(--aui-tool-call-card-clean-code);
  box-shadow: inset 0 0 0 0.5px var(--aui-tool-call-card-clean-line);
  color: var(--aui-tool-call-card-clean-muted);
  font-family: var(--aui-tool-call-card-clean-mono);
  font-size: 12px;
  line-height: 20px;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  tab-size: 2;
  transition: max-height 420ms var(--aui-tool-call-card-clean-ease);
}
.aui-tool-call-card-clean__code code { display: block; font: inherit; }
.aui-tool-call-card-clean__code::after {
  content: "";
  position: absolute;
  left: 0.5px;
  right: 0.5px;
  bottom: 0.5px;
  height: 56px;
  border-radius: 0 0 7.5px 7.5px;
  background: linear-gradient(to bottom, transparent, var(--aui-tool-call-card-clean-code));
  opacity: 0;
  transition: opacity 240ms ease;
  pointer-events: none;
}
.aui-tool-call-card-clean__code[data-capped]::after { opacity: 1; }
.aui-tool-call-card-clean__t-key { color: var(--aui-tool-call-card-clean-key); }
.aui-tool-call-card-clean__t-str { color: var(--aui-tool-call-card-clean-str); }
.aui-tool-call-card-clean__t-num { color: var(--aui-tool-call-card-clean-num); }
.aui-tool-call-card-clean__t-lit { color: var(--aui-tool-call-card-clean-lit); }

.aui-tool-call-card-clean__more {
  all: unset;
  justify-self: start;
  padding: 2px 4px;
  margin-left: -4px;
  border-radius: 6px;
  color: var(--aui-tool-call-card-clean-text);
  font-size: 12px;
  line-height: 16px;
  font-weight: 500;
  cursor: pointer;
  transition: color 160ms ease;
}

/* Error: the message on a faint red panel and an optional white Retry button */
.aui-tool-call-card-clean__error {
  display: flex;
  align-items: center;
  gap: 8px;
  min-height: 44px;
  padding: 8px 8px 8px 12px;
  border-radius: 8px;
  background: var(--aui-tool-call-card-clean-red-bg);
  box-shadow: inset 0 0 0 0.5px var(--aui-tool-call-card-clean-red-line);
}
.aui-tool-call-card-clean__error > .aui-tool-call-card-clean__err { flex: none; align-self: flex-start; width: 16px; height: 16px; margin-top: 6px; }
.aui-tool-call-card-clean__error-text {
  flex: 1;
  min-width: 0;
  margin: 0;
  color: var(--aui-tool-call-card-clean-red);
  font-size: 13px;
  line-height: 20px;
  overflow-wrap: anywhere;
}
.aui-tool-call-card-clean__retry {
  all: unset;
  box-sizing: border-box;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex: none;
  height: 28px;
  padding: 0 10px 0 6px;
  border-radius: 6px;
  background: var(--aui-tool-call-card-clean-card);
  box-shadow: var(--aui-tool-call-card-clean-shadow);
  color: var(--aui-tool-call-card-clean-strong);
  font-size: 13px;
  line-height: 20px;
  font-weight: 500;
  cursor: pointer;
  transition: background-color 160ms ease;
}
.aui-tool-call-card-clean__retry svg { width: 16px; height: 16px; fill: none; stroke: var(--aui-tool-call-card-clean-icon); stroke-width: 1.5; stroke-linecap: round; stroke-linejoin: round; }
.aui-tool-call-card-clean__retry:active svg { transform: rotate(-60deg); transition: transform 200ms var(--aui-tool-call-card-clean-ease); }

/* Group: one quiet line with the tool icons stacked on small white tiles, the cards below */
.aui-tool-call-card-clean-group { display: grid; }
.aui-tool-call-card-clean-group__head {
  all: unset;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  gap: 8px;
  justify-self: start;
  max-width: 100%;
  min-height: 32px;
  margin-left: -6px;
  padding: 4px 10px 4px 6px;
  border-radius: 8px;
  color: var(--aui-tool-call-card-clean-ink);
  cursor: pointer;
  transition: background-color 160ms ease, color 160ms ease;
}
.aui-tool-call-card-clean-group__stack { display: flex; flex: none; padding: 0.5px; }
.aui-tool-call-card-clean-group__stack .aui-tool-call-card-clean__icon {
  width: 22px;
  height: 22px;
  border-radius: 6px;
  background: var(--aui-tool-call-card-clean-card);
  box-shadow: var(--aui-tool-call-card-clean-shadow);
  animation: aui-tool-call-card-clean-pop 420ms var(--aui-tool-call-card-clean-ease) both;
}
.aui-tool-call-card-clean-group__stack .aui-tool-call-card-clean__icon + .aui-tool-call-card-clean__icon { margin-left: -4px; }
.aui-tool-call-card-clean-group__stack .aui-tool-call-card-clean__icon > svg { width: 12px; height: 12px; stroke-width: 1.5; }
.aui-tool-call-card-clean-group__title {
  display: flex;
  align-items: baseline;
  gap: 6px;
  min-width: 0;
  white-space: nowrap;
  animation: aui-tool-call-card-clean-in 360ms var(--aui-tool-call-card-clean-ease) both;
}
.aui-tool-call-card-clean-group__label {
  position: relative;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  color: inherit;
  font-weight: 500;
}
.aui-tool-call-card-clean-group__label.aui-tool-call-card-clean__shine { color: var(--aui-tool-call-card-clean-muted); }
.aui-tool-call-card-clean-group__failed { flex: none; color: var(--aui-tool-call-card-clean-red); }
.aui-tool-call-card-clean-group__time { flex: none; color: var(--aui-tool-call-card-clean-faint); font-variant-numeric: tabular-nums; }
.aui-tool-call-card-clean-group__list { display: grid; gap: 8px; padding: 6px 0 2px; }

/* A soft light sweeping over "Using tools…" */
.aui-tool-call-card-clean__shine::after {
  content: attr(data-text);
  content: attr(data-text) / "";
  position: absolute;
  inset: 0;
  white-space: nowrap;
  color: transparent;
  background: linear-gradient(90deg, transparent 38%, var(--aui-tool-call-card-clean-shine) 50%, transparent 62%) 100% 0 / 300% 100% no-repeat;
  -webkit-background-clip: text;
  background-clip: text;
  animation: aui-tool-call-card-clean-sweep 1.8s linear infinite;
  pointer-events: none;
}

@keyframes aui-tool-call-card-clean-in {
  from { opacity: 0; transform: translateY(3px); filter: blur(2px); }
  to { opacity: 1; transform: none; filter: none; }
}
@keyframes aui-tool-call-card-clean-pop {
  from { opacity: 0; transform: scale(0.6); }
  to { opacity: 1; transform: none; }
}
@keyframes aui-tool-call-card-clean-spin { to { transform: rotate(360deg); } }
@keyframes aui-tool-call-card-clean-draw { to { stroke-dashoffset: 0; } }
@keyframes aui-tool-call-card-clean-sweep {
  from { background-position: 100% 0; }
  to { background-position: 0% 0; }
}

/* Narrow (phones): a little less padding, the summary gives way first */
@container (max-width: 360px) {
  .aui-tool-call-card-clean__head { gap: 8px; padding: 0 12px; }
  .aui-tool-call-card-clean__sections { padding: 12px 12px 12px; }
}
/* Touch screens: bigger tap targets */
@media (pointer: coarse) {
  .aui-tool-call-card-clean__head { min-height: 52px; }
}
@media (prefers-reduced-motion: reduce) {
  .aui-tool-call-card-clean *,
  .aui-tool-call-card-clean-group *,
  .aui-tool-call-card-clean *::after,
  .aui-tool-call-card-clean-group *::after {
    animation-duration: 1ms !important;
    animation-delay: 0ms !important;
    animation-iteration-count: 1 !important;
    transition-duration: 1ms !important;
  }
  .aui-tool-call-card-clean__shine::after { display: none; }
  .aui-tool-call-card-clean__ok path { stroke-dashoffset: 0; }
}

/* Dark mode: follows a .dark class or data-theme="dark" on any ancestor, e.g. <html> */
:where(.dark, [data-theme="dark"]) .aui-tool-call-card-clean,
:where(.dark, [data-theme="dark"]) .aui-tool-call-card-clean-group {
  --aui-tool-call-card-clean-card: var(--aui-th-card, #1c1c1e);
  --aui-tool-call-card-clean-strong: var(--aui-fg, #ffffff);
  --aui-tool-call-card-clean-ink: var(--aui-fg, rgba(255, 255, 255, 0.9));
  --aui-tool-call-card-clean-text: var(--aui-fg, rgba(255, 255, 255, 0.62));
  --aui-tool-call-card-clean-muted: var(--aui-fg-muted, rgba(255, 255, 255, 0.46));
  --aui-tool-call-card-clean-faint: var(--aui-fg-faint, rgba(255, 255, 255, 0.3));
  --aui-tool-call-card-clean-icon: var(--aui-fg-muted, rgba(255, 255, 255, 0.5));
  --aui-tool-call-card-clean-line: var(--aui-line, rgba(255, 255, 255, 0.08));
  --aui-tool-call-card-clean-wash: rgba(255, 255, 255, 0.04);
  --aui-tool-call-card-clean-wash-big: rgba(255, 255, 255, 0.025);
  --aui-tool-call-card-clean-code: #212123;
  --aui-tool-call-card-clean-accent: var(--aui-accent, #4d8dff);
  --aui-tool-call-card-clean-red: #ff7b72;
  --aui-tool-call-card-clean-red-bg: rgba(255, 110, 100, 0.07);
  --aui-tool-call-card-clean-red-line: var(--aui-line, rgba(255, 110, 100, 0.18));
  --aui-tool-call-card-clean-key: rgba(255, 255, 255, 0.9);
  --aui-tool-call-card-clean-str: #5fc8e8;
  --aui-tool-call-card-clean-num: #f2a65a;
  --aui-tool-call-card-clean-lit: #a5a5ff;
  --aui-tool-call-card-clean-shine: #ffffff;
  --aui-tool-call-card-clean-shadow: 0 0 0 0.5px rgba(255, 255, 255, 0.1), 0 1px 2px 0 rgba(0, 0, 0, 0.4);
  --aui-tool-call-card-clean-focus: var(--aui-th-focus, rgba(77, 141, 255, 0.5));
}

/* Adaptation: a narrow parent keeps the complete name and summary readable. */
.aui-tool-call-card-clean__demo { width: 100%; max-width: 620px; min-width: 0; }
.aui-tool-call-card-clean button { touch-action: manipulation; }
.aui-tool-call-card-clean-group button { touch-action: manipulation; }
@container (max-width: 480px) {
  .aui-tool-call-card-clean__head { align-items: flex-start; gap: 8px; padding: 12px; }
  .aui-tool-call-card-clean__main { flex-direction: column; align-items: stretch; gap: 4px; }
  .aui-tool-call-card-clean__name { max-width: 100%; white-space: normal; overflow: visible; }
  .aui-tool-call-card-clean__summary { flex: auto; white-space: normal; overflow: visible; }
  .aui-tool-call-card-clean__status { margin-top: 3px; }
  .aui-tool-call-card-clean__chevron { margin-top: 3px; }
  .aui-tool-call-card-clean__error { flex-wrap: wrap; }
  .aui-tool-call-card-clean__error-text { flex-basis: calc(100% - 30px); }
  .aui-tool-call-card-clean__retry { margin: 0 0 0 22px; }
  .aui-tool-call-card-clean-group__head { margin-left: 0; padding-left: 5px; }
  .aui-tool-call-card-clean-group__title { flex-wrap: wrap; white-space: normal; }
  .aui-tool-call-card-clean-group__label { overflow: visible; overflow-wrap: anywhere; }
}
@media (pointer: coarse) {
  .aui-tool-call-card-clean__head { align-items: flex-start; padding-top: 12px; padding-bottom: 12px; }
  .aui-tool-call-card-clean__main { flex-direction: column; align-items: stretch; gap: 4px; }
  .aui-tool-call-card-clean__name { max-width: 100%; white-space: normal; overflow: visible; }
  .aui-tool-call-card-clean__summary { flex: auto; white-space: normal; overflow: visible; }
  .aui-tool-call-card-clean__status, .aui-tool-call-card-clean__chevron { margin-top: 3px; }
  .aui-tool-call-card-clean__copy { box-sizing: border-box; width: 44px; height: 44px; flex: 0 0 44px; }
  .aui-tool-call-card-clean__more, .aui-tool-call-card-clean__retry, .aui-tool-call-card-clean-group__head { box-sizing: border-box; min-width: 44px; min-height: 44px; }
  .aui-tool-call-card-clean__more { display: inline-flex; align-items: center; padding: 8px; margin-left: 0; }
  .aui-tool-call-card-clean__retry { height: auto; justify-content: center; }
}
`;

export type ToolCallCardDemoVariant = "default" | "empty" | "long" | "error" | "loading" | "group";

/** AgentDesk host example; retry replaces the failed result with a new run. */
export function ToolCallCardDemo({ variant = "default" }: { variant?: ToolCallCardDemoVariant }) {
  const [retryStatus, setRetryStatus] = useState<ToolCallStatus | null>(null);
  const retryTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (retryTimer.current !== null) clearTimeout(retryTimer.current); }, []);
  const retry = () => {
    setRetryStatus("running");
    if (retryTimer.current !== null) clearTimeout(retryTimer.current);
    retryTimer.current = setTimeout(() => setRetryStatus("success"), 1200);
  };
  const status: ToolCallStatus = retryStatus ?? (variant === "error" ? "error" : variant === "loading" ? "running" : "success");
  const long = variant === "long";
  const name = long ? "agentdesk_relay_transcript_delivery_consistency_audit_for_discord_channels" : "relay.audit";
  return <div className="aui-tool-call-card-clean__demo">
    {variant === "group" ? <ToolCallGroup defaultOpen label="도구 호출 2개 완료" duration={1840}>
      <ToolCallCard name="session.read" summary="세션 기록 24개 확인" status="success" duration={620} args={{ channel: "#runtime-check" }} result={{ turns: 24 }} />
      <ToolCallCard name="relay.compare" summary="Discord 도착 기록 대조" status="success" duration={1220} args={{ session: "codex-dev-18" }} result={{ delivered: 24, missing: 0 }} />
    </ToolCallGroup> : <ToolCallCard
      name={name}
      summary={long ? "릴리스 검증 에이전트가 긴 한국어 요청과 영문 식별자가 포함된 Discord 릴레이 기록을 끝까지 대조했습니다." : variant === "empty" ? "아직 수집한 호출 데이터가 없습니다" : status === "running" ? "Discord 기록을 대조하는 중" : status === "error" ? "릴레이 기록 읽기 실패" : "Discord 릴레이 전달 확인"}
      status={status}
      defaultOpen
      duration={status === "success" ? 1240 : undefined}
      args={variant === "empty" ? undefined : { channel: "#agentdesk-dev", session: long ? "codex_agentdesk_runtime_release_verification_20261018_long_identifier_without_spaces" : "codex-dev-18", include: ["turns", "tool-calls"] }}
      result={variant === "empty" || status !== "success" ? undefined : long ? { summary: "현재 세션의 도구 호출과 Discord 메시지를 항목별로 연결했습니다.", events: Array.from({ length: 14 }, (_, index) => ({ turn: index + 1, agent: "Codex · 릴레이 점검", status: "delivered", correlationId: `agentdesk_relay_delivery_trace_20261018_${index}_long_identifier` })) } : { delivered: 24, missing: 0, verdict: "모든 턴 전달 완료" }}
      error={status === "error" ? "세션 저장소 연결이 잠시 끊겼습니다. 다시 시도하면 같은 범위를 대조합니다. (RELAY_STORE_UNAVAILABLE)" : undefined}
      onRetry={variant === "error" && status === "error" ? retry : undefined}
      maxCodeHeight={long ? 180 : 220}
    />}
  </div>;
}
