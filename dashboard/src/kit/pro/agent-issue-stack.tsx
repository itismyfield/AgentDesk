// Clean-room implementation from public specification (agent-issue-stack-clean.md).
// No affectUI Pro source, registry, bundle, or proprietary assets were accessed or used.
"use client";

import {
  AlertTriangle,
  ChevronLeft,
  ChevronRight,
  FileCode2,
  GitBranch,
  GitMerge,
  GitPullRequest,
  ShieldAlert,
  Sparkles,
  Users,
  Wrench,
} from "lucide-react";
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
} from "react";

export type AgentIssuePriority = "urgent" | "high" | "medium" | "low";
export type AgentIssueRefKind = "pr" | "merged" | "branch";
export type AgentIssueStackVariant = "stack" | "cycle";

export interface AgentIssueRef {
  kind: AgentIssueRefKind;
  label: string;
}

export interface AgentIssueDiff {
  add: number;
  del: number;
}

export interface AgentIssueOwner {
  id: string;
  name: string;
  color?: string;
  working?: boolean;
}

export interface AgentIssue {
  id: string;
  title: string;
  text?: string;
  icon?: ReactNode;
  color?: string;
  ref?: AgentIssueRef;
  time?: string;
  priority?: AgentIssuePriority;
  users?: number;
  diff?: AgentIssueDiff;
  owner?: AgentIssueOwner;
}

export interface AgentIssueStackLabels {
  carousel: string;
  prev: string;
  next: string;
  empty: string;
  slideOf: (index: number, total: number, title: string) => string;
  workingOnIt: (name: string) => string;
  usersTouched: (formatted: string) => string;
  priority: Record<AgentIssuePriority, string>;
}

export interface AgentIssueStackProps {
  issues?: AgentIssue[];
  variant?: AgentIssueStackVariant;
  autoPlay?: boolean;
  /** Milliseconds each issue stays in front – minimum 1200ms */
  interval?: number;
  label?: string;
  labels?: Partial<AgentIssueStackLabels>;
  onChange?: (issue: AgentIssue, index: number) => void;
  className?: string;
  style?: CSSProperties;
}

const DEFAULT_LABELS: AgentIssueStackLabels = {
  carousel: "Issues",
  prev: "Previous issue",
  next: "Next issue",
  empty: "현재 에이전트가 추적 중인 이슈가 없습니다.",
  slideOf: (index, total, title) => `${index} of ${total}: ${title}`,
  workingOnIt: (name) => `${name} is on it`,
  usersTouched: (formatted) => `영향 사용자 ${formatted}명`,
  priority: {
    urgent: "긴급",
    high: "높음",
    medium: "보통",
    low: "낮음",
  },
};

export function formatIssueCount(value: number): string {
  if (!Number.isFinite(value) || value < 0) return "0";
  const n = Math.floor(value);
  if (n < 1000) return String(n);
  if (n < 1_000_000) {
    const k = n / 1000;
    return `${k >= 100 ? Math.round(k) : Number(k.toFixed(1))}K`;
  }
  const m = n / 1_000_000;
  return `${Number(m.toFixed(1))}M`;
}

function issuePixelMatrix(seed: string): boolean[] {
  const key = String(seed || "owner");
  let hash = 2166136261;
  for (let i = 0; i < key.length; i += 1) {
    hash ^= key.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  const half: boolean[] = [];
  let count = 0;
  for (let i = 0; i < 15; i += 1) {
    const on = (((hash >>> (i % 25)) ^ (hash >>> ((i * 5) % 17))) & 1) === 1;
    half.push(on);
    if (on) count += 1;
  }
  if (count < 5) {
    half[1] = true;
    half[4] = true;
    half[7] = true;
    half[10] = true;
  }
  const out: boolean[] = [];
  for (let r = 0; r < 5; r += 1) {
    out.push(half[r * 3], half[r * 3 + 1], half[r * 3 + 2], half[r * 3 + 1], half[r * 3]);
  }
  return out;
}

function OwnerMark({
  id,
  color = "#6366f1",
  working,
}: {
  id: string;
  color?: string;
  working?: boolean;
}) {
  const grid = useMemo(() => issuePixelMatrix(id), [id]);
  return (
    <span
      className="aui-agent-issue-stack-owner-mark"
      data-working={working || undefined}
      style={{ "--aui-agent-issue-stack-owner-c": color } as CSSProperties}
      aria-hidden="true"
    >
      {grid.map((on, i) => (
        <i
          key={i}
          data-on={on || undefined}
          style={on && working ? { animationDelay: `${(Math.floor(i / 5) + (i % 5)) * 80}ms` } : undefined}
        />
      ))}
    </span>
  );
}

function RefBadge({ refInfo }: { refInfo: AgentIssueRef }) {
  const Icon =
    refInfo.kind === "merged" ? GitMerge : refInfo.kind === "branch" ? GitBranch : GitPullRequest;
  return (
    <span className="aui-agent-issue-stack-ref" data-kind={refInfo.kind} title={refInfo.label}>
      <Icon size={12} aria-hidden="true" />
      <span className="aui-agent-issue-stack-ref-text">{refInfo.label}</span>
    </span>
  );
}

function PriorityBars({
  priority = "medium",
  label,
}: {
  priority?: AgentIssuePriority;
  label: string;
}) {
  const litCount = priority === "low" ? 1 : priority === "medium" ? 2 : 3;
  return (
    <span
      className="aui-agent-issue-stack-prio"
      data-priority={priority}
      title={`우선순위: ${label}`}
    >
      <span className="aui-agent-issue-stack-bars" aria-hidden="true">
        {[1, 2, 3].map((bar) => (
          <i key={bar} data-lit={bar <= litCount || undefined} />
        ))}
      </span>
      <span>{label}</span>
    </span>
  );
}

function useReducedMotion() {
  const [reduced, setReduced] = useState(
    () => typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true,
  );
  useEffect(() => {
    const mq = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    if (!mq) return;
    const sync = () => setReduced(mq.matches);
    sync();
    mq.addEventListener("change", sync);
    return () => mq.removeEventListener("change", sync);
  }, []);
  return reduced;
}

export function AgentIssueStack({
  issues: rawIssues = [],
  variant = "stack",
  autoPlay = true,
  interval = 3200,
  label,
  labels: labelOverrides,
  onChange,
  className,
  style,
}: AgentIssueStackProps) {
  const copy = useMemo(
    () => ({
      ...DEFAULT_LABELS,
      ...labelOverrides,
      priority: { ...DEFAULT_LABELS.priority, ...labelOverrides?.priority },
    }),
    [labelOverrides],
  );
  const regionLabel = label ?? copy.carousel;
  const reduced = useReducedMotion();

  const issues = useMemo(
    () =>
      (Array.isArray(rawIssues) ? rawIssues : []).filter(
        (it): it is AgentIssue => Boolean(it && typeof it === "object" && it.id),
      ),
    [rawIssues],
  );

  const safeInterval =
    typeof interval === "number" && Number.isFinite(interval) ? Math.max(1200, interval) : 3200;

  const [index, setIndex] = useState(0);
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [docHidden, setDocHidden] = useState(false);
  const [animKey, setAnimKey] = useState(0);
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const swipeStartRef = useRef<{ x: number; y: number } | null>(null);

  const activeIndex = issues.length ? ((index % issues.length) + issues.length) % issues.length : 0;

  useEffect(() => {
    if (typeof document === "undefined") return;
    const onVis = () => setDocHidden(document.hidden);
    onVis();
    document.addEventListener("visibilitychange", onVis);
    return () => document.removeEventListener("visibilitychange", onVis);
  }, []);

  const goTo = useCallback(
    (nextRaw: number) => {
      if (!issues.length) return;
      const wrapped = ((nextRaw % issues.length) + issues.length) % issues.length;
      setIndex(wrapped);
      setAnimKey((k) => k + 1);
      onChangeRef.current?.(issues[wrapped], wrapped);
    },
    [issues],
  );

  const paused = !autoPlay || reduced || hovered || focused || docHidden || issues.length < 2;

  useEffect(() => {
    if (paused) return;
    const id = window.setInterval(() => {
      goTo(activeIndex + 1);
    }, safeInterval);
    return () => window.clearInterval(id);
  }, [paused, activeIndex, safeInterval, goTo]);

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (issues.length < 2) return;
    if (e.key === "ArrowRight" || e.key === "ArrowDown") {
      e.preventDefault();
      goTo(activeIndex + 1);
    } else if (e.key === "ArrowLeft" || e.key === "ArrowUp") {
      e.preventDefault();
      goTo(activeIndex - 1);
    } else if (e.key === "Home") {
      e.preventDefault();
      goTo(0);
    } else if (e.key === "End") {
      e.preventDefault();
      goTo(issues.length - 1);
    }
  };

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (issues.length < 2) return;
    swipeStartRef.current = { x: e.clientX, y: e.clientY };
  };

  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    const start = swipeStartRef.current;
    swipeStartRef.current = null;
    if (!start || issues.length < 2) return;
    const dx = e.clientX - start.x;
    const dy = e.clientY - start.y;
    if (Math.abs(dx) >= 36 && Math.abs(dx) > Math.abs(dy)) {
      if (dx < 0) goTo(activeIndex + 1);
      else goTo(activeIndex - 1);
    }
  };

  const current = issues[activeIndex];
  const prevIssue = issues.length > 1 ? issues[(activeIndex - 1 + issues.length) % issues.length] : null;
  const nextIssue = issues.length > 1 ? issues[(activeIndex + 1) % issues.length] : null;
  const thirdIssue = issues.length > 2 ? issues[(activeIndex + 2) % issues.length] : null;

  const renderTile = (issue: AgentIssue) => {
    const tint = issue.color ?? "#6366f1";
    return (
      <span
        className="aui-agent-issue-stack-tile"
        style={{ "--aui-agent-issue-stack-tint": tint } as CSSProperties}
        aria-hidden="true"
      >
        {issue.icon ?? <Wrench size={14} />}
      </span>
    );
  };

  return (
    <section
      className={["aui-agent-issue-stack", className].filter(Boolean).join(" ")}
      style={style}
      data-variant={variant}
      role="region"
      aria-roledescription="carousel"
      aria-label={regionLabel}
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => setHovered(false)}
      onFocusCapture={() => setFocused(true)}
      onBlurCapture={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
          setFocused(false);
        }
      }}
    >
      <style href="aui-agent-issue-stack" precedence="default">
        {css}
      </style>

      {/* Announce newly selected issue politely when paused by user interaction */}
      <div className="aui-agent-issue-stack-sr" role="status" aria-live="polite">
        {current && (hovered || focused || !autoPlay || reduced)
          ? copy.slideOf(activeIndex + 1, issues.length, current.title)
          : ""}
      </div>

      {!current ? (
        <div className="aui-agent-issue-stack-empty">{copy.empty}</div>
      ) : (
        <>
          {variant === "cycle" && prevIssue && (
            <button
              type="button"
              className="aui-agent-issue-stack-strip"
              aria-label={`${copy.prev}: ${prevIssue.title}`}
              onClick={() => goTo(activeIndex - 1)}
            >
              {renderTile(prevIssue)}
              <span className="aui-agent-issue-stack-strip-title">{prevIssue.title}</span>
              {prevIssue.ref && <RefBadge refInfo={prevIssue.ref} />}
            </button>
          )}

          <div className="aui-agent-issue-stack-deck">
            {variant === "stack" && thirdIssue && (
              <div className="aui-agent-issue-stack-ghost" data-depth="2" aria-hidden="true" />
            )}
            {variant === "stack" && nextIssue && (
              <div className="aui-agent-issue-stack-ghost" data-depth="1" aria-hidden="true" />
            )}

            <div
              role="group"
              aria-roledescription="slide"
              aria-label={copy.slideOf(activeIndex + 1, issues.length, current.title)}
              tabIndex={0}
              className="aui-agent-issue-stack-card"
              onKeyDown={onKeyDown}
              onPointerDown={onPointerDown}
              onPointerUp={onPointerUp}
            >
              <div key={`${current.id}-${animKey}`} className="aui-agent-issue-stack-card-inner">
              <div className="aui-agent-issue-stack-card-top">
                <div className="aui-agent-issue-stack-top-left">
                  {renderTile(current)}
                  {current.ref && <RefBadge refInfo={current.ref} />}
                </div>
                {current.time && (
                  <time className="aui-agent-issue-stack-time" title={current.time}>
                    {current.time}
                  </time>
                )}
              </div>

              <h4 className="aui-agent-issue-stack-title" title={current.title}>
                {current.title}
              </h4>

              <p className="aui-agent-issue-stack-text" title={current.text}>
                {current.text || "\u00A0"}
              </p>

              <div className="aui-agent-issue-stack-meta">
                <div className="aui-agent-issue-stack-signals">
                  <PriorityBars
                    priority={current.priority ?? "medium"}
                    label={copy.priority[current.priority ?? "medium"]}
                  />

                  {typeof current.users === "number" && Number.isFinite(current.users) && (
                    <span
                      className="aui-agent-issue-stack-stat"
                      title={copy.usersTouched(formatIssueCount(current.users))}
                    >
                      <Users size={12} aria-hidden="true" />
                      <span>{formatIssueCount(current.users)}</span>
                    </span>
                  )}

                  {current.diff && (
                    <span
                      className="aui-agent-issue-stack-diff"
                      title={`변경 +${formatIssueCount(current.diff.add)} / -${formatIssueCount(current.diff.del)}`}
                    >
                      <span className="aui-agent-issue-stack-add">+{formatIssueCount(current.diff.add)}</span>
                      <span className="aui-agent-issue-stack-del">-{formatIssueCount(current.diff.del)}</span>
                    </span>
                  )}
                </div>

                {current.owner && (
                  <div
                    className="aui-agent-issue-stack-owner"
                    title={current.owner.working ? copy.workingOnIt(current.owner.name) : current.owner.name}
                  >
                    <OwnerMark
                      id={current.owner.id}
                      color={current.owner.color}
                      working={current.owner.working && !reduced}
                    />
                    <span className="aui-agent-issue-stack-owner-name">{current.owner.name}</span>
                    {current.owner.working && (
                      <span className="aui-agent-issue-stack-sr">
                        {" "}
                        — {copy.workingOnIt(current.owner.name)}
                      </span>
                    )}
                  </div>
                )}
              </div>
              </div>
            </div>
          </div>

          {variant === "cycle" && nextIssue && (
            <button
              type="button"
              className="aui-agent-issue-stack-strip"
              aria-label={`${copy.next}: ${nextIssue.title}`}
              onClick={() => goTo(activeIndex + 1)}
            >
              {renderTile(nextIssue)}
              <span className="aui-agent-issue-stack-strip-title">{nextIssue.title}</span>
              {nextIssue.ref && <RefBadge refInfo={nextIssue.ref} />}
            </button>
          )}

          {/* Accessible >=44x44px navigation controls */}
          <div className="aui-agent-issue-stack-nav">
            <button
              type="button"
              className="aui-agent-issue-stack-btn"
              disabled={issues.length < 2}
              aria-label={copy.prev}
              onClick={() => goTo(activeIndex - 1)}
            >
              <ChevronLeft size={16} aria-hidden="true" />
            </button>

            <span className="aui-agent-issue-stack-counter" aria-hidden="true">
              {activeIndex + 1} / {issues.length}
            </span>

            <button
              type="button"
              className="aui-agent-issue-stack-btn"
              disabled={issues.length < 2}
              aria-label={copy.next}
              onClick={() => goTo(activeIndex + 1)}
            >
              <ChevronRight size={16} aria-hidden="true" />
            </button>
          </div>
        </>
      )}
    </section>
  );
}

const css = /* css */ `
.aui-agent-issue-stack {
  --aui-agent-issue-stack-card: var(--aui-bg-2, #ffffff);
  --aui-agent-issue-stack-subtle: var(--aui-bg-1, #f8fafc);
  --aui-agent-issue-stack-ink: var(--aui-fg, #182235);
  --aui-agent-issue-stack-dim: var(--aui-fg-dim, #465269);
  --aui-agent-issue-stack-muted: var(--aui-fg-muted, #64748b);
  --aui-agent-issue-stack-faint: var(--aui-fg-faint, #94a3b8);
  --aui-agent-issue-stack-line: var(--aui-line, #e2e8f0);
  --aui-agent-issue-stack-urgent: var(--aui-err, #ea580c);
  --aui-agent-issue-stack-add: var(--aui-ok, #15803d);
  --aui-agent-issue-stack-del: var(--aui-err, #dc2626);
  --aui-agent-issue-stack-focus: var(--aui-focus, #2563eb);
  box-sizing: border-box;
  container-type: inline-size;
  width: 100%;
  max-width: 360px;
  min-width: 0;
  margin: 0 auto;
  display: grid;
  gap: 8px;
  color: var(--aui-agent-issue-stack-ink);
  font: 13px/1.5 var(--aui-font-sans, "Inter", ui-sans-serif, system-ui, sans-serif);
  word-break: keep-all;
  overflow-wrap: anywhere;
}
.aui-agent-issue-stack *, .aui-agent-issue-stack *::before, .aui-agent-issue-stack *::after {
  box-sizing: border-box;
}
.aui-agent-issue-stack-sr {
  position: absolute;
  width: 1px;
  height: 1px;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
}
.aui-agent-issue-stack-empty {
  padding: 24px 16px;
  border: 1px solid var(--aui-agent-issue-stack-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-agent-issue-stack-card);
  text-align: center;
  color: var(--aui-agent-issue-stack-muted);
}
.aui-agent-issue-stack-deck {
  position: relative;
  padding-top: 12px;
  min-width: 0;
}
.aui-agent-issue-stack[data-variant="cycle"] .aui-agent-issue-stack-deck {
  padding-top: 0;
}
.aui-agent-issue-stack-ghost {
  position: absolute;
  left: 0;
  right: 0;
  height: 48px;
  border-radius: var(--aui-r-lg, 16px);
  border: 1px solid var(--aui-agent-issue-stack-line);
  background: var(--aui-agent-issue-stack-card);
  pointer-events: none;
}
.aui-agent-issue-stack-ghost[data-depth="1"] {
  top: 6px;
  transform: scale(0.96);
  opacity: 0.72;
}
.aui-agent-issue-stack-ghost[data-depth="2"] {
  top: 0;
  transform: scale(0.92);
  opacity: 0.42;
}
.aui-agent-issue-stack-card {
  position: relative;
  z-index: 1;
  min-height: 164px;
  padding: 14px;
  border: 1px solid var(--aui-agent-issue-stack-line);
  border-radius: var(--aui-r-lg, 16px);
  background: var(--aui-agent-issue-stack-card);
  box-shadow: var(--aui-shadow-sm, 0 10px 24px rgba(15, 23, 42, 0.06));
  outline: none;
  touch-action: pan-y;
}
.aui-agent-issue-stack-card-inner {
  display: grid;
  grid-template-rows: auto auto 38px auto;
  gap: 8px;
  min-width: 0;
  animation: aui-agent-issue-stack-enter 240ms cubic-bezier(0.22, 1, 0.36, 1) both;
}
.aui-agent-issue-stack-card:focus-visible,
.aui-agent-issue-stack-strip:focus-visible,
.aui-agent-issue-stack-btn:focus-visible {
  outline: 2px solid var(--aui-agent-issue-stack-focus);
  outline-offset: 2px;
}
.aui-agent-issue-stack-card-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-width: 0;
}
.aui-agent-issue-stack-top-left {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  flex: 1 1 auto;
}
.aui-agent-issue-stack-tile {
  flex: none;
  display: grid;
  place-items: center;
  width: 26px;
  height: 26px;
  border-radius: 8px;
  color: var(--aui-agent-issue-stack-tint, #6366f1);
  background: color-mix(in srgb, var(--aui-agent-issue-stack-tint, #6366f1) 14%, transparent);
}
.aui-agent-issue-stack-ref {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-width: 0;
  max-width: 160px;
  padding: 2px 7px;
  border-radius: 6px;
  background: var(--aui-agent-issue-stack-subtle);
  border: 1px solid var(--aui-agent-issue-stack-line);
  color: var(--aui-agent-issue-stack-dim);
  font-family: var(--aui-font-mono, ui-monospace, "SF Mono", monospace);
  font-size: 11.5px;
}
.aui-agent-issue-stack-ref-text {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.aui-agent-issue-stack-time {
  flex: none;
  color: var(--aui-agent-issue-stack-muted);
  font-size: 11.5px;
  white-space: nowrap;
}
.aui-agent-issue-stack-title {
  margin: 0;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 14px;
  font-weight: 600;
  line-height: 1.35;
}
.aui-agent-issue-stack-text {
  margin: 0;
  color: var(--aui-agent-issue-stack-dim);
  font-size: 12.5px;
  line-height: 19px;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.aui-agent-issue-stack-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px 10px;
  padding-top: 6px;
  border-top: 1px solid color-mix(in srgb, var(--aui-agent-issue-stack-line) 70%, transparent);
  font-size: 11.5px;
}
.aui-agent-issue-stack-signals {
  display: inline-flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  color: var(--aui-agent-issue-stack-muted);
}
.aui-agent-issue-stack-prio {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.aui-agent-issue-stack-prio[data-priority="urgent"] {
  color: var(--aui-agent-issue-stack-urgent);
  font-weight: 600;
}
.aui-agent-issue-stack-bars {
  display: inline-flex;
  align-items: flex-end;
  gap: 2px;
  height: 11px;
}
.aui-agent-issue-stack-bars > i {
  width: 2.5px;
  border-radius: 1px;
  background: var(--aui-agent-issue-stack-faint);
  opacity: 0.35;
}
.aui-agent-issue-stack-bars > i:nth-child(1) { height: 4px; }
.aui-agent-issue-stack-bars > i:nth-child(2) { height: 7px; }
.aui-agent-issue-stack-bars > i:nth-child(3) { height: 11px; }
.aui-agent-issue-stack-bars > i[data-lit] {
  background: currentColor;
  opacity: 1;
}
.aui-agent-issue-stack-stat {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-variant-numeric: tabular-nums;
}
.aui-agent-issue-stack-diff {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-family: var(--aui-font-mono, ui-monospace, "SF Mono", monospace);
  font-variant-numeric: tabular-nums;
}
.aui-agent-issue-stack-add { color: var(--aui-agent-issue-stack-add); }
.aui-agent-issue-stack-del { color: var(--aui-agent-issue-stack-del); }
.aui-agent-issue-stack-owner {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  max-width: 140px;
}
.aui-agent-issue-stack-owner-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: var(--aui-agent-issue-stack-ink);
  font-weight: 500;
}
.aui-agent-issue-stack-owner-mark {
  flex: none;
  display: grid;
  grid-template-columns: repeat(5, 2.2px);
  gap: 1.1px;
}
.aui-agent-issue-stack-owner-mark > i {
  width: 2.2px;
  height: 2.2px;
  border-radius: 0.6px;
  background: var(--aui-agent-issue-stack-owner-c, #6366f1);
  opacity: 0.1;
}
.aui-agent-issue-stack-owner-mark > i[data-on] {
  opacity: 0.92;
}
.aui-agent-issue-stack-owner-mark[data-working] > i[data-on] {
  animation: aui-agent-issue-stack-twinkle 1050ms ease-in-out infinite;
}
.aui-agent-issue-stack-strip {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  min-height: 44px;
  padding: 6px 12px;
  border: 1px solid var(--aui-agent-issue-stack-line);
  border-radius: 12px;
  background: var(--aui-agent-issue-stack-subtle);
  color: var(--aui-agent-issue-stack-dim);
  font: inherit;
  text-align: left;
  cursor: pointer;
  touch-action: manipulation;
  min-width: 0;
}
.aui-agent-issue-stack-strip-title {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12.5px;
  font-weight: 500;
}
@container (max-width: 319px) {
  .aui-agent-issue-stack-strip .aui-agent-issue-stack-ref {
    display: none;
  }
}
.aui-agent-issue-stack-nav {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.aui-agent-issue-stack-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 44px;
  min-width: 44px;
  height: 44px;
  min-height: 44px;
  padding: 0;
  border: 1px solid var(--aui-agent-issue-stack-line);
  border-radius: 11px;
  background: var(--aui-agent-issue-stack-card);
  color: var(--aui-agent-issue-stack-ink);
  cursor: pointer;
  touch-action: manipulation;
}
.aui-agent-issue-stack-btn:disabled {
  opacity: 0.45;
  cursor: default;
}
.aui-agent-issue-stack-counter {
  color: var(--aui-agent-issue-stack-muted);
  font-size: 12px;
  font-variant-numeric: tabular-nums;
}
@keyframes aui-agent-issue-stack-enter {
  from {
    opacity: 0;
    transform: translateY(6px) scale(0.985);
  }
  to {
    opacity: 1;
    transform: none;
  }
}
@keyframes aui-agent-issue-stack-twinkle {
  0%, 100% { opacity: 0.95; }
  50% { opacity: 0.25; }
}
@media (prefers-reduced-motion: reduce) {
  .aui-agent-issue-stack *, .aui-agent-issue-stack *::before, .aui-agent-issue-stack *::after {
    animation: none !important;
    transition: none !important;
  }
}
:where(.dark, [data-theme="dark"]) .aui-agent-issue-stack {
  --aui-agent-issue-stack-card: var(--aui-bg-2, #191e29);
  --aui-agent-issue-stack-subtle: var(--aui-bg-1, #222936);
  --aui-agent-issue-stack-ink: var(--aui-fg, #f2f5fa);
  --aui-agent-issue-stack-dim: var(--aui-fg-dim, #c4cddd);
  --aui-agent-issue-stack-muted: var(--aui-fg-muted, #9aa8bd);
  --aui-agent-issue-stack-faint: var(--aui-fg-faint, #738198);
  --aui-agent-issue-stack-line: var(--aui-line, #333d50);
  --aui-agent-issue-stack-urgent: var(--aui-err, #fb923c);
  --aui-agent-issue-stack-add: var(--aui-ok, #62d697);
  --aui-agent-issue-stack-del: var(--aui-err, #f77987);
  --aui-agent-issue-stack-focus: var(--aui-focus, #9692ff);
}
`;

const DEMO_ISSUES: AgentIssue[] = [
  {
    id: "auth-key",
    ref: { kind: "pr", label: "#412" },
    icon: <ShieldAlert size={14} />,
    color: "#ec4899",
    time: "4분 전",
    title: "서명 키 교체 직후 세션 발급 누락 수정",
    text: "키 롤오버 구간에서 이전 공개키 캐시가 일찍 만료되었습니다. 분류 에이전트가 원인을 좁히고 회귀 테스트를 실행 중입니다.",
    priority: "urgent",
    users: 12400,
    owner: { id: "triage", name: "Triage", color: "#ec4899", working: true },
  },
  {
    id: "csv-export",
    ref: { kind: "branch", label: "feat/billing-csv-stream" },
    icon: <FileCode2 size={14} />,
    color: "#f59e0b",
    time: "18분 전",
    title: "정산 내역 CSV 스트리밍 내보내기 추가",
    text: "대용량 월간 원장을 메모리 급증 없이 청크 단위로 내려받도록 변환기를 분리했습니다.",
    priority: "medium",
    diff: { add: 214, del: 12 },
    owner: { id: "builder", name: "Builder", color: "#8b5cf6", working: true },
  },
  {
    id: "relay-dedup",
    ref: { kind: "merged", label: "#408" },
    icon: <Sparkles size={14} />,
    color: "#10b981",
    time: "42분 전",
    title: "Discord 재연결 시 중복 응답 전송 차단",
    text: "동일 턴 correlation ID에 대해 멱등성 키를 기록하여 게이트웨이 재접속 후 중복 발송을 막았습니다.",
    priority: "high",
    users: 84,
    diff: { add: 68, del: 19 },
    owner: { id: "reviewer", name: "Reviewer", color: "#10b981", working: false },
  },
];

export function AgentIssueStackDemo({
  variant,
  state,
}: {
  variant?: string;
  state?: string;
}) {
  const mode = state ?? variant ?? "default";
  if (mode === "empty") {
    return <AgentIssueStack key="empty" issues={[]} label="빈 이슈 스택" />;
  }
  if (mode === "error") {
    return (
      <AgentIssueStack
        key="error"
        autoPlay={false}
        label="긴급 장애 이슈"
        issues={[
          {
            id: "incident-1",
            ref: { kind: "pr", label: "#501" },
            icon: <AlertTriangle size={14} />,
            color: "#ef4444",
            time: "방금",
            title: "워커 큐 데드락 감지 및 긴급 롤백 대기",
            text: "동시 락 경합으로 배치 레인 응답이 지연되어 자동 완화 절차를 준비 중입니다.",
            priority: "urgent",
            users: 48200,
            owner: { id: "runtime", name: "Runtime", color: "#ef4444", working: true },
          },
          ...DEMO_ISSUES.slice(1),
        ]}
      />
    );
  }
  if (mode === "long") {
    const longIssues: AgentIssue[] = DEMO_ISSUES.map((it, idx) =>
      idx === 0
        ? {
            ...it,
            ref: {
              kind: "branch",
              label: "fix/agentdesk_extremely_long_branch_identifier_for_narrow_mobile_container_test",
            },
            title:
              "아주 긴 한국어 이슈 제목과 공백 없는 식별자 agentdesk_session_token_rotation_consistency_guard 검증",
            text: "긴 본문 설명도 두 줄까지만 카드 안에서 안정적으로 표시되고 카드 높이가 흔들리지 않으며 전체 문장은 툴팁과 접근성 레이블로 보존됩니다. 추가 문장이 이어져도 레이아웃이 깨지지 않습니다.",
          }
        : it,
    );
    return <AgentIssueStack key="long" variant="cycle" autoPlay={false} issues={longIssues} />;
  }
  return (
    <AgentIssueStack
      key={mode}
      variant={mode === "cycle" ? "cycle" : "stack"}
      autoPlay={mode !== "interactive"}
      issues={DEMO_ISSUES}
      label="에이전트 발견 이슈"
    />
  );
}
