// Adapted from affectUI (https://github.com/flohoeller/affectui @ f83f008), MIT License, Copyright (c) 2026 Florian Höller (adfects). See LICENSE.affectui.
// Changes: scoped styles; 44px touch targets; wrapping controls and long text; 16px input; stable exiting swap keys; truthful clipboard errors; finite version bounds; AgentDesk demos.
"use client";

import { Fragment, useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode, type Ref } from "react";

/*
 * Message Actions (Clean) – the small bar under an AI chat message, in one self-contained file.
 * Clean style: ghost icon buttons with thin or solid 16px glyphs, a pressed action takes the selected-tab look,
 * the feedback reasons are tab buttons and Send is the dark chip. Made to sit as the last row of a white card.
 *   · Copy: the icon turns into a green check and the tooltip says "Copied"
 *   · Regenerate: the arrow spins once; with more than one version a "‹ 2 / 3 ›" switcher unfolds next to it
 *   · Thumbs up / down fill with a little pop; thumbs down unfolds a short feedback row with reasons and a send button
 *   · Read aloud: the speaker becomes a tiny equalizer while it plays, a second press stops it
 * The bar stays quiet (faded) until the message is hovered or something inside it is focused.
 * MessageText (also exported) crossfades the message itself when the version changes.
 * The styles are injected below, so no extra files are needed.
 */

export type MessageActionKey = "copy" | "regenerate" | "feedback" | "speak";
export type FeedbackKind = "up" | "down";

export type MessageActionsProps = {
  /** The message text – copied to the clipboard by Copy and used to time Read aloud */
  text?: string;
  /** Which actions to show, in this order */
  actions?: MessageActionKey[];
  /** All versions of the message, or just how many there are. From 2 on the version switcher shows */
  versions?: number | string[];
  /** Controlled version (0-based index) */
  version?: number;
  /** Starting version when uncontrolled – defaults to the newest */
  defaultVersion?: number;
  /** Called with the version index picked in the switcher */
  onVersionChange?: (index: number) => void;
  /** Called after Copy, with `text` */
  onCopy?: (text?: string) => void;
  /** Called when Regenerate is pressed – add a version and the switcher jumps to it */
  onRegenerate?: () => void;
  /** Keeps the regenerate arrow spinning while a new version is written */
  regenerating?: boolean;
  /** "up" or "down" when a thumb is pressed, null when it is taken back, and "down" with a reason when the feedback row is sent */
  onFeedback?: (kind: FeedbackKind | null, reason?: string) => void;
  /** Quick reasons in the feedback row. "Other" opens a small text field */
  reasons?: string[];
  /** Called with true when Read aloud starts and false when it stops */
  onSpeak?: (playing: boolean) => void;
  /** Controlled playing state, e.g. tied to your speech player */
  speaking?: boolean;
  /** How long an uncontrolled read aloud plays, in ms – defaults to an estimate from `text` */
  speakDuration?: number;
  /** Faded until the message is hovered (default true). Put data-ui-message on the message wrapper */
  quiet?: boolean;
  /** Accessible name of the bar */
  label?: string;
  className?: string;
};

/* ---------- Helpers ---------- */

const reduced = () =>
  typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/** Text that changes without a jump: the old one fades out underneath while the new one fades in */
function Swap({ id, children, className }: { id: string; children: ReactNode; className?: string }) {
  type Line = { id: string; seq: number; node: ReactNode };
  const committed = useRef<{ id: string; node: ReactNode }>({ id, node: children });
  const [shown, setShown] = useState<{ id: string; seq: number }>({ id, seq: 0 });
  const [out, setOut] = useState<Line | null>(null);
  if (shown.id !== id) {
    const nextSeq = shown.seq + 1;
    setOut({ id: committed.current.id, seq: shown.seq, node: committed.current.node });
    setShown({ id, seq: nextSeq });
  }
  useLayoutEffect(() => {
    committed.current = { id, node: children };
  });
  useEffect(() => {
    if (!out) return;
    const timer = window.setTimeout(() => {
      setOut((current) => (current && current.seq === out.seq ? null : current));
    }, 300);
    return () => window.clearTimeout(timer);
  }, [out]);
  return (
    <span className={["aui-message-actions-clean__swap", className].filter(Boolean).join(" ")}>
      {out && (
        <span key={`out-${out.seq}-${out.id}`} className="aui-message-actions-clean__swap-item" data-out="" aria-hidden="true">
          {out.node}
        </span>
      )}
      <span key={`in-${shown.seq}-${id}`} className="aui-message-actions-clean__swap-item">
        {children}
      </span>
    </span>
  );
}

/**
 * The message itself, crossfading when `version` changes: the old text fades out underneath while the new one fades in,
 * and the block eases to its new height.
 */
export function MessageText({ version, children, className }: { version: string | number; children: ReactNode; className?: string }) {
  const inner = useRef<HTMLDivElement>(null);
  const [height, setHeight] = useState<number | undefined>(undefined);
  useEffect(() => {
    const el = inner.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => setHeight(el.offsetHeight));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  return (
    <div className={["aui-message-actions-clean-text", className].filter(Boolean).join(" ")} style={{ height }}>
      <style href="aui-message-actions-clean" precedence="default">
        {css}
      </style>
      <div ref={inner} className="aui-message-actions-clean-text__inner">
        <Swap id={String(version)} className="aui-message-actions-clean-text__swap">
          {children}
        </Swap>
      </div>
    </div>
  );
}

/* ---------- Icons ---------- */

const Glyph = ({ d, solid }: { d: string; solid?: boolean }) => (
  <svg viewBox="0 0 16 16" className="aui-message-actions-clean__glyph" data-solid={solid || undefined} aria-hidden="true">
    <path d={d} />
  </svg>
);
/** The speaker: a solid body with two thin sound waves */
const Speaker = () => (
  <svg viewBox="0 0 16 16" className="aui-message-actions-clean__glyph" aria-hidden="true">
    <path className="aui-message-actions-clean__fill" d="M7.4 3.2a.6.6 0 0 1 1 .46v8.68a.6.6 0 0 1-1 .46L4.6 10.5H3A1.5 1.5 0 0 1 1.5 9V7A1.5 1.5 0 0 1 3 5.5h1.6l2.8-2.3Z" />
    <path d="M10.6 6.2a2.6 2.6 0 0 1 0 3.6M12.4 4.4a5.2 5.2 0 0 1 0 7.2" />
  </svg>
);
const icons = {
  copy: "M5.5 2A1.5 1.5 0 0 0 4 3.5V4h5A3 3 0 0 1 12 7v5h.5a1.5 1.5 0 0 0 1.5-1.5v-7A1.5 1.5 0 0 0 12.5 2h-7ZM3.5 5A1.5 1.5 0 0 0 2 6.5v6A1.5 1.5 0 0 0 3.5 14H9a1.5 1.5 0 0 0 1.5-1.5v-6A1.5 1.5 0 0 0 9 5H3.5Z",
  check: "M1.5 8a6.5 6.5 0 1 1 13 0 6.5 6.5 0 0 1-13 0Zm8.9-1.2a.5.5 0 0 0-.8-.6L7.44 9.23 6.35 8.15a.5.5 0 1 0-.7.7l1.5 1.5a.5.5 0 0 0 .76-.06l2.5-3.5Z",
  tick: "M3.5 8.5 6.5 11.5 12.5 4.5",
  redo: "M13 8a5 5 0 1 1-1.46-3.54M13 2.5v2.5h-2.5",
  thumb: "M4.5 7v6.5H3a1 1 0 0 1-1-1V8a1 1 0 0 1 1-1h1.5Zm1 6.5h5.95a1.5 1.5 0 0 0 1.47-1.2l.86-4.3A1.5 1.5 0 0 0 12.31 6.2H9.5l.42-2.08A1.4 1.4 0 0 0 7.3 3.1L5.5 6.8v6.7Z",
  next: "M10.85 7.65a.5.5 0 0 1 0 .7L7.2 12a.5.5 0 0 1-.7-.7L9.79 8 6.5 4.7a.5.5 0 1 1 .7-.7l3.65 3.65Z",
  close: "m4.5 4.5 7 7m0-7-7 7",
};

const DEFAULT_ACTIONS: MessageActionKey[] = ["copy", "regenerate", "feedback", "speak"];
const cleanActions = (list: unknown): MessageActionKey[] =>
  Array.isArray(list) ? [...new Set(list)].filter((k): k is MessageActionKey => DEFAULT_ACTIONS.includes(k)) : DEFAULT_ACTIONS;
const DEFAULT_REASONS = ["Not accurate", "Too long", "Didn't follow instructions", "Other"];

export function MessageActions({
  text,
  actions: actionsProp = DEFAULT_ACTIONS,
  versions,
  version,
  defaultVersion,
  onVersionChange,
  onCopy,
  onRegenerate,
  regenerating = false,
  onFeedback,
  reasons = DEFAULT_REASONS,
  onSpeak,
  speaking,
  speakDuration,
  quiet = true,
  label = "Message actions",
  className,
}: MessageActionsProps) {
  const uid = useId();
  const actions = cleanActions(actionsProp);
  const count = Math.max(1, typeof versions === "number" ? (Number.isFinite(versions) ? Math.floor(versions) : 1) : (Array.isArray(versions) ? versions.length : 1));

  /* ----- Versions ----- */
  const [inner, setInner] = useState(() => Math.min(count - 1, Math.max(0, (defaultVersion !== undefined && Number.isFinite(defaultVersion) ? Math.floor(defaultVersion) : count - 1))));
  const [seenCount, setSeenCount] = useState(count);
  const [vote, setVote] = useState<FeedbackKind | null>(null);
  const [panel, setPanel] = useState(false);
  const [reason, setReason] = useState<string | null>(null);
  const [other, setOther] = useState("");
  const [sent, setSent] = useState(false);
  if (seenCount !== count) {
    // A new version arrived: show it, and its vote starts fresh
    if (count > seenCount) {
      setInner(count - 1);
      setVote(null);
      setPanel(false);
    }
    setSeenCount(count);
  }
  const index = Math.min(count - 1, Math.max(0, Number.isFinite(version ?? inner) ? Math.floor(version ?? inner) : 0));
  const goTo = (i: number) => {
    const next = Math.min(count - 1, Math.max(0, i));
    if (next === index) return;
    if (version === undefined) setInner(next);
    onVersionChange?.(next);
    announce(`Version ${next + 1} of ${count}`);
  };

  /* ----- Status line for screen readers ----- */
  const [status, setStatus] = useState("");
  const announce = (s: string) => setStatus((old) => (old === s ? `${s} ` : s));

  /* ----- Copy ----- */
  const [copied, setCopied] = useState(0);
  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(0), 1600);
    return () => window.clearTimeout(t);
  }, [copied]);
  const copy = async () => {
    // Hosts may supply their own copy implementation even when text is omitted.
    onCopy?.(text);
    if (text === undefined || !navigator.clipboard?.writeText) {
      announce(onCopy ? '복사 요청을 연결된 앱에 전달했습니다.' : '복사할 수 없습니다. 메시지 본문을 선택해 복사해 주세요.');
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
      setCopied(Date.now());
      announce('Copied');
    } catch {
      announce(onCopy ? '복사 요청을 연결된 앱에 전달했습니다. 기본 클립보드 접근은 허용되지 않았습니다.' : '클립보드 접근이 허용되지 않았습니다. 메시지 본문을 선택해 복사해 주세요.');
    }
  };

  /* ----- Regenerate ----- */
  const [spin, setSpin] = useState(0);
  const regenerate = () => {
    setSpin((s) => s + 1);
    onRegenerate?.();
    announce("Regenerating");
  };

  /* ----- Feedback ----- */
  const thumbsUp = () => {
    if (vote === "up") {
      setVote(null);
      onFeedback?.(null);
      return;
    }
    setVote("up");
    setPanel(false);
    onFeedback?.("up");
    announce("Marked as good response");
  };
  const thumbsDown = () => {
    if (vote === "down") {
      setVote(null);
      setPanel(false);
      onFeedback?.(null);
      return;
    }
    setVote("down");
    setPanel(true);
    setSent(false);
    setReason(null);
    setOther("");
    onFeedback?.("down");
    announce("Marked as bad response. Tell us what went wrong below");
  };
  const send = () => {
    if (!reason || sent) return;
    onFeedback?.("down", reason === "Other" ? other.trim() || "Other" : reason);
    setSent(true);
    announce("Thanks for the feedback");
  };
  useEffect(() => {
    if (!sent) return;
    const t = window.setTimeout(() => setPanel(false), reduced() ? 1200 : 1500);
    return () => window.clearTimeout(t);
  }, [sent]);
  const downRef = useRef<HTMLButtonElement>(null);
  const closePanel = () => {
    setPanel(false);
    downRef.current?.focus();
  };

  /* ----- Read aloud ----- */
  const [innerSpeaking, setInnerSpeaking] = useState(false);
  const playing = speaking ?? innerSpeaking;
  const words = text ? text.trim().split(/\s+/).length : 0;
  const duration = typeof speakDuration === "number" && Number.isFinite(speakDuration) && speakDuration > 0 ? speakDuration : Math.max(2600, words * 380);
  useEffect(() => {
    if (speaking !== undefined || !innerSpeaking) return;
    const t = window.setTimeout(() => {
      setInnerSpeaking(false);
      onSpeak?.(false);
      announce("Finished reading");
    }, duration);
    return () => window.clearTimeout(t);
    // onSpeak is read when the timer ends – a new function each render must not restart it
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [innerSpeaking, speaking, duration]);
  const speak = () => {
    const next = !playing;
    if (speaking === undefined) setInnerSpeaking(next);
    onSpeak?.(next);
    announce(next ? "Reading aloud" : "Stopped reading");
  };

  const active = Boolean(copied) || panel || playing || regenerating;

  /* ----- One button with its tooltip ----- */
  const button = (o: {
    key: string;
    tip: string;
    labelText: string;
    onClick: () => void;
    children: ReactNode;
    pressed?: boolean;
    flash?: boolean;
    extra?: Record<string, string | undefined>;
    expanded?: boolean;
    controls?: string;
    refEl?: Ref<HTMLButtonElement>;
  }) => (
    <span className="aui-message-actions-clean__item" key={o.key} data-flash={o.flash ? "" : undefined}>
      <button
        ref={o.refEl}
        type="button"
        className={`aui-message-actions-clean__btn aui-message-actions-clean__btn--${o.key}`}
        aria-label={o.labelText}
        aria-pressed={o.pressed}
        aria-expanded={o.expanded}
        aria-controls={o.controls}
        disabled={o.key === "regenerate" && regenerating}
        onClick={o.onClick}
        {...o.extra}
      >
        {o.children}
      </button>
      <span className="aui-message-actions-clean__tip" aria-hidden="true">
        <Swap id={o.tip}>{o.tip}</Swap>
      </span>
    </span>
  );

  const parts: ReactNode[] = actions.map((key) => {
    if (key === "copy")
      return button({
        key: "copy",
        tip: copied ? "Copied" : "Copy",
        labelText: copied ? "Copied" : "Copy message",
        onClick: copy,
        flash: Boolean(copied),
        extra: { "data-done": copied ? "" : undefined },
        children: (
          <span className="aui-message-actions-clean__icon aui-message-actions-clean__morph">
            <span className="aui-message-actions-clean__layer" data-on={copied ? undefined : ""}>
              <Glyph d={icons.copy} solid />
            </span>
            <span className="aui-message-actions-clean__layer aui-message-actions-clean__layer--check" data-on={copied ? "" : undefined}>
              <Glyph d={icons.check} solid />
            </span>
          </span>
        ),
      });
    if (key === "regenerate")
      return (
        <span className="aui-message-actions-clean__regen" key="regenerate">
          {button({
            key: "regenerate",
            tip: regenerating ? "Writing…" : "Regenerate",
            labelText: "Regenerate response",
            onClick: regenerate,
            extra: { "data-busy": regenerating ? "" : undefined },
            children: (
              <span className="aui-message-actions-clean__icon">
                <span className="aui-message-actions-clean__spin" key={spin} data-spin={spin ? "" : undefined}>
                  <Glyph d={icons.redo} />
                </span>
              </span>
            ),
          })}
          <span className="aui-message-actions-clean__versions" data-open={count > 1 ? "" : undefined} inert={count < 2}>
            <span className="aui-message-actions-clean__versions-clip" role="group" aria-label="Versions">
              <button
                type="button"
                className="aui-message-actions-clean__step"
                data-dir="prev"
                aria-label="Previous version"
                disabled={index === 0}
                onClick={() => goTo(index - 1)}
              >
                <Glyph d={icons.next} solid />
              </button>
              <span className="aui-message-actions-clean__count" aria-label={`Version ${index + 1} of ${count}`}>
                <Swap id={String(index)} className="aui-message-actions-clean__count-now">
                  {index + 1}
                </Swap>
                <span aria-hidden="true">/</span>
                <Swap id={String(count)}>{count}</Swap>
              </span>
              <button
                type="button"
                className="aui-message-actions-clean__step"
                data-dir="next"
                aria-label="Next version"
                disabled={index >= count - 1}
                onClick={() => goTo(index + 1)}
              >
                <Glyph d={icons.next} solid />
              </button>
            </span>
          </span>
        </span>
      );
    if (key === "feedback")
      return (
        <Fragment key="feedback">
          {button({
          key: "up",
          tip: vote === "up" ? "Thanks!" : "Good response",
          labelText: "Good response",
          pressed: vote === "up",
          onClick: thumbsUp,
          children: (
            <span className="aui-message-actions-clean__icon aui-message-actions-clean__thumb">
              <Glyph d={icons.thumb} solid />
            </span>
          ),
        })}
        {button({
          key: "down",
          tip: "Bad response",
          labelText: "Bad response",
          pressed: vote === "down",
          expanded: panel,
          controls: `${uid}-feedback`,
          onClick: thumbsDown,
          refEl: downRef,
          children: (
            <span className="aui-message-actions-clean__icon aui-message-actions-clean__thumb">
              <Glyph d={icons.thumb} solid />
            </span>
          ),
        })}
        </Fragment>
      );
    return button({
      key: "speak",
      tip: playing ? "Stop" : "Read aloud",
      labelText: playing ? "Stop reading" : "Read aloud",
      pressed: playing,
      onClick: speak,
      children: (
        <span className="aui-message-actions-clean__icon aui-message-actions-clean__morph">
          <span className="aui-message-actions-clean__layer" data-on={playing ? undefined : ""}>
            <Speaker />
          </span>
          <span className="aui-message-actions-clean__layer aui-message-actions-clean__eq" data-on={playing ? "" : undefined}>
            <i />
            <i />
            <i />
            <i />
          </span>
        </span>
      ),
    });
  });

  const onPanelKey = (e: KeyboardEvent) => {
    if (e.key === "Escape") {
      e.stopPropagation();
      closePanel();
    }
  };

  return (
    <div
      className={["aui-message-actions-clean", className].filter(Boolean).join(" ")}
      data-quiet={quiet ? "" : undefined}
      data-active={active ? "" : undefined}
    >
      <style href="aui-message-actions-clean" precedence="default">
        {css}
      </style>

      <div className="aui-message-actions-clean__bar" role="group" aria-label={label}>
        {parts}
      </div>

      {actions.includes("feedback") && (
        <div id={`${uid}-feedback`} className="aui-message-actions-clean__fold" data-open={panel ? "" : undefined} inert={!panel}>
          <div className="aui-message-actions-clean__clip">
            <div className="aui-message-actions-clean__panel" role="group" aria-labelledby={`${uid}-ask`} onKeyDown={onPanelKey}>
              <div className="aui-message-actions-clean__panel-head">
                <span id={`${uid}-ask`} className="aui-message-actions-clean__ask">
                  What went wrong?
                </span>
                <button type="button" className="aui-message-actions-clean__close" aria-label="Close feedback" onClick={closePanel}>
                  <Glyph d={icons.close} />
                </button>
              </div>
              <div className="aui-message-actions-clean__chips">
                {(Array.isArray(reasons) ? reasons : []).map((r, i) => (
                  <button
                    key={`${r}-${i}`}
                    type="button"
                    className="aui-message-actions-clean__chip"
                    aria-pressed={reason === r}
                    disabled={sent}
                    onClick={() => setReason(reason === r ? null : r)}
                  >
                    {r}
                  </button>
                ))}
                <button
                  type="button"
                  className="aui-message-actions-clean__send"
                  data-sent={sent ? "" : undefined}
                  disabled={!reason || sent}
                  aria-disabled={sent || undefined}
                  onClick={send}
                >
                  <Swap id={sent ? "sent" : "send"}>
                    {sent ? (
                      <>
                        <Glyph d={icons.tick} />
                        Thanks!
                      </>
                    ) : (
                      "Send"
                    )}
                  </Swap>
                </button>
              </div>
              {Array.isArray(reasons) && reasons.includes("Other") && (
                <div className="aui-message-actions-clean__fold" data-open={reason === "Other" && !sent ? "" : undefined} inert={reason !== "Other" || sent}>
                  <div className="aui-message-actions-clean__clip">
                    <input
                      className="aui-message-actions-clean__input"
                      value={other}
                      placeholder="Tell us more (optional)"
                      aria-label="What went wrong, in your words"
                      onChange={(e) => setOther(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") send();
                      }}
                    />
                  </div>
                </div>
              )}
            </div>
          </div>
        </div>
      )}

      <span className="aui-message-actions-clean__sr" aria-live="polite">
        {status}
      </span>
    </div>
  );
}

const css = /* css */ `
/* Colors and motion as variables – override them on .aui-message-actions-clean */
.aui-message-actions-clean {
  --aui-message-actions-clean-card: var(--aui-th-card, #ffffff);
  --aui-message-actions-clean-strong: var(--aui-fg, #000000);
  --aui-message-actions-clean-ink: var(--aui-fg, rgba(0, 0, 0, 0.88));
  --aui-message-actions-clean-text: var(--aui-fg, rgba(0, 0, 0, 0.61));
  --aui-message-actions-clean-muted: var(--aui-fg-muted, rgba(0, 0, 0, 0.45));
  --aui-message-actions-clean-faint: var(--aui-fg-faint, rgba(0, 0, 0, 0.27));
  --aui-message-actions-clean-icon: var(--aui-fg-muted, rgba(0, 0, 0, 0.447));
  --aui-message-actions-clean-line: var(--aui-line, rgba(0, 0, 0, 0.06));
  --aui-message-actions-clean-fill: rgba(0, 0, 0, 0.06);
  --aui-message-actions-clean-wash: rgba(0, 0, 0, 0.03);
  --aui-message-actions-clean-solid: rgba(0, 0, 0, 0.88);
  --aui-message-actions-clean-solid-hover: rgba(0, 0, 0, 0.8);
  --aui-message-actions-clean-on-solid: #fcfcfc;
  --aui-message-actions-clean-accent: var(--aui-accent, rgba(0, 96, 226, 0.765));
  --aui-message-actions-clean-ok: var(--aui-ok, #1a9a52);
  --aui-message-actions-clean-ok-bg: rgba(26, 154, 82, 0.08);
  /* Strokes are shadows: a 0.5px hairline plus a soft lift */
  --aui-message-actions-clean-shadow: 0 0 0 0.5px rgba(0, 0, 0, 0.06), 0 1px 1px -1px rgba(0, 0, 0, 0.1), 0 1px 2px 0 rgba(0, 0, 0, 0.05);
  --aui-message-actions-clean-shadow-pop: 0 0 0 0.5px rgba(0, 0, 0, 0.08), 0 12px 28px -10px rgba(0, 0, 0, 0.16), 0 1px 2px 0 rgba(0, 0, 0, 0.05);
  --aui-message-actions-clean-focus: var(--aui-th-focus, rgba(0, 96, 226, 0.35));
  --aui-message-actions-clean-ease: cubic-bezier(0.22, 1, 0.36, 1);
  box-sizing: border-box;
  display: block;
  width: 100%;
  min-width: 0;
  container-type: inline-size;
  font-family: "Inter", "InterVariable", ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
  font-size: 13px;
  font-weight: 400;
  line-height: 20px;
  color: var(--aui-message-actions-clean-ink);
  text-align: left;
  -webkit-font-smoothing: antialiased;
}
.aui-message-actions-clean *, .aui-message-actions-clean *::before, .aui-message-actions-clean *::after { box-sizing: border-box; }
:where(.aui-message-actions-clean) button { margin: 0; padding: 0; border: 0; background: none; font: inherit; color: inherit; text-align: inherit; cursor: pointer; -webkit-tap-highlight-color: transparent; }
.aui-message-actions-clean button:focus-visible, .aui-message-actions-clean input:focus-visible { outline: 2px solid var(--aui-message-actions-clean-focus); outline-offset: 1px; }
.aui-message-actions-clean svg { display: block; flex: none; }
.aui-message-actions-clean__sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }

/* ----- The bar: quiet until the message is hovered, something inside is focused or busy ----- */
.aui-message-actions-clean__bar { display: flex; align-items: center; gap: 2px; min-height: 28px; transition: opacity 240ms ease; }
.aui-message-actions-clean[data-quiet] .aui-message-actions-clean__bar { opacity: 0.6; }
.aui-message-actions-clean[data-quiet]:hover .aui-message-actions-clean__bar,
.aui-message-actions-clean[data-quiet]:focus-within .aui-message-actions-clean__bar,
.aui-message-actions-clean[data-quiet][data-active] .aui-message-actions-clean__bar,
:where([data-ui-message]:hover, [data-ui-message]:focus-within) .aui-message-actions-clean[data-quiet] .aui-message-actions-clean__bar { opacity: 1; }

/* Ghost icon buttons; pressed takes the selected-tab look */
.aui-message-actions-clean__item { position: relative; display: inline-flex; flex: none; }
.aui-message-actions-clean__btn { display: grid; place-items: center; width: 28px; height: 28px; border-radius: 6px; color: var(--aui-message-actions-clean-icon); transition: background-color 160ms ease, color 160ms ease, box-shadow 160ms ease; }
.aui-message-actions-clean__btn:hover { background: var(--aui-message-actions-clean-wash); color: var(--aui-message-actions-clean-ink); }
.aui-message-actions-clean__btn:active .aui-message-actions-clean__icon { transform: scale(0.9); }
.aui-message-actions-clean__btn[aria-pressed="true"],
.aui-message-actions-clean__btn[aria-pressed="true"]:hover { background: var(--aui-message-actions-clean-fill); box-shadow: inset 0 0 0 0.5px var(--aui-message-actions-clean-line); color: var(--aui-message-actions-clean-ink); }
.aui-message-actions-clean__btn--copy[data-done] { color: var(--aui-message-actions-clean-ok); }

.aui-message-actions-clean__icon { position: relative; display: grid; place-items: center; width: 16px; height: 16px; transition: transform 160ms var(--aui-message-actions-clean-ease); }
.aui-message-actions-clean__glyph { width: 16px; height: 16px; fill: none; stroke: currentColor; stroke-width: 1.1; stroke-linecap: round; stroke-linejoin: round; }
.aui-message-actions-clean__glyph[data-solid] { fill: currentColor; stroke: none; }
.aui-message-actions-clean__fill { fill: currentColor; stroke: none; }

/* Two icons on top of each other – one blurs away while the other comes in */
.aui-message-actions-clean__morph { display: grid; }
.aui-message-actions-clean__layer { grid-area: 1 / 1; display: grid; place-items: center; opacity: 0; transform: scale(0.6); filter: blur(2px); transition: opacity 200ms ease, transform 300ms var(--aui-message-actions-clean-ease), filter 200ms ease; }
.aui-message-actions-clean__layer[data-on] { opacity: 1; transform: none; filter: none; }

/* Regenerate spins once per press, and keeps going while busy */
.aui-message-actions-clean__spin { display: grid; place-items: center; }
.aui-message-actions-clean__spin[data-spin] { animation: aui-message-actions-clean-spin 640ms var(--aui-message-actions-clean-ease); }
.aui-message-actions-clean__btn[data-busy] { color: var(--aui-message-actions-clean-ink); }
.aui-message-actions-clean__btn[data-busy] .aui-message-actions-clean__spin { animation: aui-message-actions-clean-spin 900ms linear infinite; }

/* Thumbs: down is the same glyph turned upside down; a vote gives it a little pop */
.aui-message-actions-clean__btn--down .aui-message-actions-clean__glyph { transform: scaleY(-1); }
.aui-message-actions-clean__btn[aria-pressed="true"] .aui-message-actions-clean__thumb { animation: aui-message-actions-clean-pop 420ms var(--aui-message-actions-clean-ease); }

/* Read aloud: four bars in the accent blue that bounce while it plays */
.aui-message-actions-clean__eq { display: flex; align-items: center; justify-content: center; gap: 2px; width: 16px; height: 16px; color: var(--aui-message-actions-clean-accent); }
.aui-message-actions-clean__eq i { display: block; width: 2px; height: 11px; border-radius: 1px; background: currentColor; transform: scaleY(0.3); }
.aui-message-actions-clean__eq[data-on] i { animation: aui-message-actions-clean-eq 900ms ease-in-out infinite; }
.aui-message-actions-clean__eq[data-on] i:nth-child(2) { animation-delay: -300ms; animation-duration: 760ms; }
.aui-message-actions-clean__eq[data-on] i:nth-child(3) { animation-delay: -520ms; animation-duration: 1000ms; }
.aui-message-actions-clean__eq[data-on] i:nth-child(4) { animation-delay: -140ms; animation-duration: 820ms; }

/* ----- Tooltips: a small white popover above the button – on hover after a beat, on keyboard focus, and briefly after Copy ----- */
.aui-message-actions-clean__tip { position: absolute; bottom: calc(100% + 6px); left: 50%; z-index: 3; display: block; width: max-content; padding: 2px 8px; border-radius: 6px; background: var(--aui-message-actions-clean-card); box-shadow: var(--aui-message-actions-clean-shadow-pop); font-size: 12px; font-weight: 500; line-height: 20px; color: var(--aui-message-actions-clean-ink); white-space: nowrap; pointer-events: none; opacity: 0; transform: translate(-50%, 3px); transition: opacity 140ms ease, transform 200ms var(--aui-message-actions-clean-ease); }
.aui-message-actions-clean__btn:focus-visible + .aui-message-actions-clean__tip,
.aui-message-actions-clean__item[data-flash] .aui-message-actions-clean__tip { opacity: 1; transform: translate(-50%, 0); transition-delay: 0ms; }
@media (hover: hover) {
  .aui-message-actions-clean__item:hover .aui-message-actions-clean__tip { opacity: 1; transform: translate(-50%, 0); transition-delay: 380ms; }
}

/* ----- Version switcher: unfolds next to Regenerate once there are two versions ----- */
.aui-message-actions-clean__regen { display: inline-flex; align-items: center; flex: none; }
.aui-message-actions-clean__versions { display: grid; grid-template-columns: 0fr; opacity: 0; transition: grid-template-columns 420ms var(--aui-message-actions-clean-ease), opacity 220ms ease; }
.aui-message-actions-clean__versions[data-open] { grid-template-columns: 1fr; opacity: 1; transition: grid-template-columns 420ms var(--aui-message-actions-clean-ease), opacity 320ms ease 100ms; }
.aui-message-actions-clean__versions-clip { display: flex; align-items: center; min-width: 0; overflow: hidden; padding-right: 2px; }
.aui-message-actions-clean__step { display: grid; flex: none; place-items: center; width: 20px; height: 28px; border-radius: 6px; color: var(--aui-message-actions-clean-icon); transition: background-color 160ms ease, color 160ms ease, opacity 160ms ease; }
.aui-message-actions-clean__step[data-dir="prev"] .aui-message-actions-clean__glyph { transform: scaleX(-1); }
.aui-message-actions-clean__step:hover:not(:disabled) { background: var(--aui-message-actions-clean-wash); color: var(--aui-message-actions-clean-ink); }
.aui-message-actions-clean__step:disabled { cursor: default; opacity: 0.45; }
.aui-message-actions-clean__count { display: inline-flex; align-items: center; gap: 2px; padding: 0 2px; font-size: 12px; line-height: 16px; color: var(--aui-message-actions-clean-faint); white-space: nowrap; font-variant-numeric: tabular-nums; }
.aui-message-actions-clean__count-now { color: var(--aui-message-actions-clean-ink); font-weight: 500; }
.aui-message-actions-clean__count > .aui-message-actions-clean__swap:last-child { color: var(--aui-message-actions-clean-muted); }

/* ----- Swapping text ----- */
.aui-message-actions-clean__swap { display: inline-grid; min-width: 0; }
.aui-message-actions-clean__swap-item { grid-area: 1 / 1; display: inline-flex; align-items: center; justify-content: center; gap: 4px; min-width: 0; animation: aui-message-actions-clean-in 300ms ease both; }
.aui-message-actions-clean__swap-item[data-out] { animation: aui-message-actions-clean-out 220ms ease both; }

/* ----- Feedback row: unfolds below the bar, no card of its own – it sits in the card the bar sits in ----- */
.aui-message-actions-clean__fold { display: grid; grid-template-rows: 0fr; opacity: 0; transition: grid-template-rows 420ms var(--aui-message-actions-clean-ease), opacity 220ms ease; }
.aui-message-actions-clean__fold[data-open] { grid-template-rows: 1fr; opacity: 1; transition: grid-template-rows 420ms var(--aui-message-actions-clean-ease), opacity 320ms ease 80ms; }
.aui-message-actions-clean__clip { min-height: 0; overflow: hidden; margin: -3px; padding: 3px; }  /* the 3px keep hairlines and focus rings from being clipped */
.aui-message-actions-clean__panel { padding: 10px 8px 8px; }
.aui-message-actions-clean__panel-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; min-height: 24px; }
.aui-message-actions-clean__ask { font-size: 13px; font-weight: 500; line-height: 20px; color: var(--aui-message-actions-clean-strong); }
.aui-message-actions-clean__close { display: grid; flex: none; place-items: center; width: 24px; height: 24px; margin-right: -4px; border-radius: 6px; color: var(--aui-message-actions-clean-icon); transition: background-color 160ms ease, color 160ms ease; }
.aui-message-actions-clean__close:hover { background: var(--aui-message-actions-clean-wash); color: var(--aui-message-actions-clean-ink); }
.aui-message-actions-clean__chips { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-top: 8px; }
/* Reasons: the tab-button look – a hairline, gray text; the picked one gets the gray fill */
.aui-message-actions-clean__chip { height: 28px; padding: 4px 10px; border-radius: 6px; box-shadow: inset 0 0 0 0.5px var(--aui-message-actions-clean-line); font-size: 13px; font-weight: 500; line-height: 20px; color: var(--aui-message-actions-clean-text); white-space: nowrap; transition: background-color 140ms ease, color 140ms ease, opacity 200ms ease; }
.aui-message-actions-clean__chip:hover:not(:disabled) { background: var(--aui-message-actions-clean-wash); color: var(--aui-message-actions-clean-ink); }
.aui-message-actions-clean__chip[aria-pressed="true"], .aui-message-actions-clean__chip[aria-pressed="true"]:hover:not(:disabled) { background: var(--aui-message-actions-clean-fill); color: var(--aui-message-actions-clean-ink); }
.aui-message-actions-clean__chip:disabled { cursor: default; }
.aui-message-actions-clean__chip:disabled:not([aria-pressed="true"]) { opacity: 0.45; }
/* Send: the dark chip; once sent a soft green fill */
.aui-message-actions-clean__send { display: inline-flex; align-items: center; justify-content: center; min-width: 60px; height: 28px; margin-left: auto; padding: 0 10px; border-radius: 6px; background: var(--aui-message-actions-clean-solid); font-size: 13px; font-weight: 500; line-height: 20px; color: var(--aui-message-actions-clean-on-solid); white-space: nowrap; transition: background-color 220ms ease, color 220ms ease, opacity 200ms ease; }
.aui-message-actions-clean__send:hover:not(:disabled):not([data-sent]) { background: var(--aui-message-actions-clean-solid-hover); }
.aui-message-actions-clean__send:disabled { cursor: default; opacity: 0.3; }
.aui-message-actions-clean__send[data-sent] { cursor: default; background: var(--aui-message-actions-clean-ok-bg); color: var(--aui-message-actions-clean-ok); }
.aui-message-actions-clean__send .aui-message-actions-clean__glyph { width: 14px; height: 14px; stroke-width: 1.5; }
.aui-message-actions-clean__input { display: block; width: 100%; height: 32px; margin-top: 8px; padding: 0 10px; border: 0; border-radius: 6px; background: var(--aui-message-actions-clean-card); box-shadow: var(--aui-message-actions-clean-shadow); font: inherit; font-size: 16px; line-height: 20px; color: var(--aui-message-actions-clean-ink); outline: none; }
.aui-message-actions-clean__input::placeholder { color: var(--aui-message-actions-clean-faint); }

/* ----- Message text that crossfades between versions (MessageText) ----- */
.aui-message-actions-clean-text { overflow: hidden; transition: height 360ms var(--aui-message-actions-clean-ease, cubic-bezier(0.22, 1, 0.36, 1)); }
.aui-message-actions-clean-text__swap { display: grid; }
.aui-message-actions-clean-text__swap > .aui-message-actions-clean__swap-item { display: block; animation: aui-message-actions-clean-text-in 420ms ease both; }
.aui-message-actions-clean-text__swap > .aui-message-actions-clean__swap-item[data-out] { animation: aui-message-actions-clean-out 260ms ease both; }

@keyframes aui-message-actions-clean-in { from { opacity: 0; filter: blur(2px); } }
@keyframes aui-message-actions-clean-text-in { from { opacity: 0; filter: blur(3px); } }
@keyframes aui-message-actions-clean-out { from { opacity: 1; } to { opacity: 0; filter: blur(2px); } }
@keyframes aui-message-actions-clean-spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } }
@keyframes aui-message-actions-clean-pop { 0% { transform: scale(1); } 40% { transform: scale(1.22) rotate(-8deg); } 100% { transform: scale(1); } }
@keyframes aui-message-actions-clean-eq { 0%, 100% { transform: scaleY(0.3); } 50% { transform: scaleY(1); } }

/* Narrow: the feedback row stacks its send button under the reasons */
@container (max-width: 320px) {
  .aui-message-actions-clean__send { flex-basis: 100%; }
}

@media (pointer: coarse) {
  .aui-message-actions-clean[data-quiet] .aui-message-actions-clean__bar { opacity: 1; }
  .aui-message-actions-clean__btn { width: 36px; height: 36px; }
  .aui-message-actions-clean__step { width: 28px; height: 36px; }
  .aui-message-actions-clean__chip, .aui-message-actions-clean__send { height: 34px; padding-top: 7px; padding-bottom: 7px; }
  .aui-message-actions-clean__close { width: 32px; height: 32px; }
  .aui-message-actions-clean__input { height: 38px; }
}

@media (prefers-reduced-motion: reduce) {
  .aui-message-actions-clean *, .aui-message-actions-clean *::before, .aui-message-actions-clean *::after, .aui-message-actions-clean-text, .aui-message-actions-clean-text * { animation: none !important; transition: none !important; }
  .aui-message-actions-clean__eq[data-on] i:nth-child(odd) { transform: scaleY(0.8); }
  .aui-message-actions-clean__eq[data-on] i:nth-child(even) { transform: scaleY(0.5); }
}

/* Dark mode: follows a .dark class or data-theme="dark" on any ancestor, e.g. <html> */
:where(.dark, [data-theme="dark"]) .aui-message-actions-clean {
  --aui-message-actions-clean-card: var(--aui-th-card, #1c1c1e);
  --aui-message-actions-clean-strong: var(--aui-fg, #ffffff);
  --aui-message-actions-clean-ink: var(--aui-fg, rgba(255, 255, 255, 0.9));
  --aui-message-actions-clean-text: var(--aui-fg, rgba(255, 255, 255, 0.62));
  --aui-message-actions-clean-muted: var(--aui-fg-muted, rgba(255, 255, 255, 0.46));
  --aui-message-actions-clean-faint: var(--aui-fg-faint, rgba(255, 255, 255, 0.3));
  --aui-message-actions-clean-icon: var(--aui-fg-muted, rgba(255, 255, 255, 0.5));
  --aui-message-actions-clean-line: var(--aui-line, rgba(255, 255, 255, 0.08));
  --aui-message-actions-clean-fill: rgba(255, 255, 255, 0.08);
  --aui-message-actions-clean-wash: rgba(255, 255, 255, 0.04);
  --aui-message-actions-clean-solid: rgba(255, 255, 255, 0.9);
  --aui-message-actions-clean-solid-hover: rgba(255, 255, 255, 0.8);
  --aui-message-actions-clean-on-solid: #1c1c1e;
  --aui-message-actions-clean-accent: var(--aui-accent, #4d8dff);
  --aui-message-actions-clean-ok: var(--aui-ok, #3ec27a);
  --aui-message-actions-clean-ok-bg: rgba(62, 194, 122, 0.14);
  --aui-message-actions-clean-shadow: 0 0 0 0.5px rgba(255, 255, 255, 0.1), 0 1px 2px 0 rgba(0, 0, 0, 0.4);
  --aui-message-actions-clean-shadow-pop: 0 0 0 0.5px rgba(255, 255, 255, 0.12), 0 12px 28px -10px rgba(0, 0, 0, 0.6);
  --aui-message-actions-clean-focus: var(--aui-th-focus, rgba(77, 141, 255, 0.5));
}

/* Fit narrow panels without squeezing any action target. */
.aui-message-actions-clean, .aui-message-actions-clean-text { word-break: keep-all; overflow-wrap: anywhere; }
.aui-message-actions-clean button, .aui-message-actions-clean input { touch-action: manipulation; }
.aui-message-actions-clean button:disabled { cursor: default; }
.aui-message-actions-clean__bar { flex-wrap: wrap; row-gap: 6px; }
.aui-message-actions-clean__chip { max-width: 100%; height: auto; min-height: 28px; padding-block: 5px; white-space: normal; overflow-wrap: anywhere; }
.aui-message-actions-clean__input { font-size: 16px; }
.aui-message-actions-clean__item:first-child .aui-message-actions-clean__tip { left: 0; transform: translateY(3px); }
.aui-message-actions-clean__item:first-child[data-flash] .aui-message-actions-clean__tip, .aui-message-actions-clean__item:first-child:hover .aui-message-actions-clean__tip, .aui-message-actions-clean__item:first-child .aui-message-actions-clean__btn:focus-visible + .aui-message-actions-clean__tip { transform: translateY(0); }
@container (max-width: 350px) {
  .aui-message-actions-clean__panel { padding-inline: 10px; }
  .aui-message-actions-clean__chips { align-items: stretch; }
  .aui-message-actions-clean__send { margin-left: 0; }
}
@media (pointer: coarse) {
  .aui-message-actions-clean .aui-message-actions-clean__btn, .aui-message-actions-clean .aui-message-actions-clean__step, .aui-message-actions-clean .aui-message-actions-clean__close { width: 44px; height: 44px; min-width: 44px; min-height: 44px; }
  .aui-message-actions-clean .aui-message-actions-clean__chip, .aui-message-actions-clean .aui-message-actions-clean__send { min-width: 44px; min-height: 44px; height: auto; }
  .aui-message-actions-clean .aui-message-actions-clean__input { min-height: 44px; }
  .aui-message-actions-clean[data-quiet] .aui-message-actions-clean__bar { opacity: 1; }
}
`;

export type MessageActionsDemoVariant = 'default' | 'long' | 'loading';

export function MessageActionsDemo({ variant = 'default' }: { variant?: MessageActionsDemoVariant }) {
  const [versions, setVersions] = useState<string[]>(() => variant === 'long' ? [
    '릴레이 재시도 로그를 비교했습니다. 모든 에이전트 세션이 복구되었으며, 검증 과정에서 생성된 임시 기록과 장시간 실행 중인 작업을 구분해 다음 검토자가 확인할 수 있도록 정리했습니다.\nagentdesk_discord_relay_message_queue_recovery_verification_20261018_complete',
    '긴 한국어 결과 요약: Discord 채널별로 도구 호출, 사용자 입력, 완료 응답을 대조했습니다. 동일한 요청의 중복 전달 없이 작업이 이어졌습니다. 추가 확인 항목은 agentdesk_background_agent_runtime_observability_20261018_release_candidate입니다.',
  ] : ['도구 호출 12건을 확인했습니다. Discord 릴레이는 정상입니다.', 'AgentDesk 검증이 끝났습니다. 도구 호출 12건과 Discord 응답이 모두 기록되었습니다.']);
  const [version, setVersion] = useState(versions.length - 1);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState('');
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const text = variant === 'loading' ? '에이전트가 도구 실행 기록을 바탕으로 응답을 작성하고 있습니다…' : versions[version] ?? versions[0];
  function regenerateDemo() {
    if (busy) return;
    setBusy(true);
    setFeedback('새 응답을 준비하고 있습니다.');
    timer.current = window.setTimeout(() => {
      const next = versions.length;
      setVersions((previous) => [...previous, `검토 ${next + 1} · AgentDesk 릴레이와 도구 호출 기록을 다시 확인했습니다. 추가 조치가 필요한 항목은 없습니다.`]);
      setVersion(next);
      setBusy(false);
      setFeedback('새 버전을 추가했습니다. 이전·다음 버튼으로 비교할 수 있습니다.');
    }, 700);
  }
  return <article className="aui-message-actions-clean-demo" data-ui-message="">
    <style>{`.aui-message-actions-clean-demo { box-sizing:border-box; width:100%; max-width:520px; min-width:0; padding:20px; border:1px solid #e5e5e8; border-radius:10px; background:#fff; color:#29292e; font:14px/1.65 system-ui,sans-serif; word-break:keep-all; overflow-wrap:anywhere; } .aui-message-actions-clean-demo p { margin:0 0 14px; white-space:pre-wrap; } .aui-message-actions-clean-demo .aui-message-actions-clean-demo-status { margin:14px 0 0; font-size:12px; color:#73737c; } :where(.dark,[data-theme="dark"]) .aui-message-actions-clean-demo { background:#1c1c1e; color:#ededf0; border-color:#37373d; } :where(.dark,[data-theme="dark"]) .aui-message-actions-clean-demo .aui-message-actions-clean-demo-status { color:#a2a2ad; } @media(pointer:coarse) { .aui-message-actions-clean-demo { padding:16px; } }`}</style>
    <MessageText version={`${version}-${variant}`}><p>{text}</p></MessageText>
    <MessageActions text={text} versions={variant === 'loading' ? 1 : versions} version={variant === 'loading' ? 0 : version} onVersionChange={setVersion} onRegenerate={regenerateDemo} regenerating={variant === 'loading' || busy} quiet={false} reasons={['근거 부족', 'Too long', '도구 결과와 불일치', 'Other']} onCopy={() => setFeedback('현재 메시지 복사를 요청했습니다.')} onFeedback={(kind, reason) => setFeedback(kind ? `${kind === 'up' ? '도움이 됨' : '개선 필요'}${reason ? ` · ${reason}` : ''} 의견을 기록했습니다.` : '의견 선택을 해제했습니다.')} onSpeak={(playing) => setFeedback(playing ? '음성 재생 요청을 전달했습니다. 이 예시는 재생 상태 표시를 보여줍니다.' : '음성 재생 상태 표시를 종료했습니다.')} />
    <p className="aui-message-actions-clean-demo-status" role="status">{feedback || (variant === 'loading' ? '응답 작성 중에는 재생성 요청이 비활성화됩니다.' : '복사·재생성·의견·읽기 상태를 조작해 볼 수 있습니다.')}</p>
  </article>;
}
