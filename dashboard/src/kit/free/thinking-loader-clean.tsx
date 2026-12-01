// Adapted from affectUI (https://github.com/flohoeller/affectui @ f83f008), MIT License, Copyright (c) 2026 Florian Höller (adfects). See LICENSE.affectui.
// Changes: isolated slug styles; measured labels wrap within the host container at any width; meaningful empty phases; long-run duration formatting (1m 15s, 2h 05m, 3d 4h); AgentDesk demos and accessible completion control.
"use client";

import { useEffect, useLayoutEffect, useRef, useState } from "react";

/*
 * Thinking Loader (clean style) – a small "the model is working" chip, in a single self-contained file.
 * One white chip with hairline shadows, a thin eight-ray spinner in the accent blue and a quiet gray
 * label with a darker band sweeping over it. The label walks through phases (Thinking → Searching
 * the web → …): the old one rolls up and blurs out, the new one rolls in, and the chip glides to its
 * new width. When done, the spinner turns into a check and the label settles on "Thought for 6s".
 * The styles are injected below, so no extra files are needed.
 */

export type ThinkingLoaderProps = {
  /** Labels to walk through, one after another */
  phases?: string[];
  /** Time per phase, in ms */
  interval?: number;
  /** Show a specific phase instead of advancing on a timer – e.g. from your stream events */
  phase?: number;
  /** Start over after the last phase instead of holding it */
  loop?: boolean;
  /** Finished: the spinner turns into a check and the label into doneLabel */
  done?: boolean;
  /** Label once done – a string, or a function that gets the seconds since the loader started */
  doneLabel?: string | ((seconds: number) => string);
  size?: "sm" | "md";
  /** "pill" = bordered capsule, "plain" = just the spinner and the label, e.g. inside a chat bubble */
  variant?: "pill" | "plain";
  className?: string;
};

const DEFAULT_PHASES = ["Thinking", "Searching the web", "Reading sources", "Writing response"];
const RAYS = Array.from({ length: 8 }, (_, i) => i);

/** 75s reads "1m 15s", a long run "2h 05m" or "3d 4h" */
export function formatThinkingDuration(rawSeconds: number) {
  const s = Number.isFinite(rawSeconds) ? Math.max(0, Math.floor(rawSeconds)) : 0;
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  return h < 24 ? `${h}h ${String(m % 60).padStart(2, "0")}m` : `${Math.floor(h / 24)}d ${h % 24}h`;
}

export function ThinkingLoader({
  phases: phasesProp = DEFAULT_PHASES,
  interval: intervalProp = 2200,
  phase,
  loop = false,
  done = false,
  doneLabel = (s) => `Thought for ${formatThinkingDuration(s)}`,
  size = "md",
  variant = "pill",
  className,
}: ThinkingLoaderProps) {
  const phases = Array.isArray(phasesProp) ? phasesProp.map((p) => String(p ?? "")) : [];
  const interval = Number.isFinite(intervalProp) && intervalProp > 0 ? Math.max(intervalProp, 200) : 2200;
  const [step, setStep] = useState(0);
  const [started, setStarted] = useState(() => Date.now());
  const [seconds, setSeconds] = useState<number | null>(null);

  // Read the clock in the same render that turns done on – and restart it when work starts again
  const elapsed = seconds ?? Math.max(1, Math.round((Date.now() - started) / 1000));
  if (done && seconds === null) setSeconds(elapsed);
  if (!done && seconds !== null) {
    setSeconds(null);
    setStarted(Date.now());
    setStep(0);
  }

  // Advance through the phases on a timer – unless the phase is controlled
  useEffect(() => {
    if (done || (phase !== undefined && Number.isFinite(phase)) || phases.length < 2) return;
    const id = window.setInterval(() => {
      setStep((s) => (s + 1 < phases.length ? s + 1 : loop ? 0 : s));
    }, interval);
    return () => window.clearInterval(id);
  }, [done, phase, phases.length, interval, loop]);

  const wanted = phase !== undefined && Number.isFinite(phase) ? Math.floor(phase) : step;
  const index = Math.min(Math.max(wanted, 0), Math.max(phases.length - 1, 0));
  const label = String((done ? (typeof doneLabel === "function" ? doneLabel(elapsed) : doneLabel) : (phases[index] ?? "Waiting for agent")) ?? "");

  // The label on screen and the one rolling out – swapped during render so both animate in the same frame
  const [shown, setShown] = useState({ key: 0, text: label });
  const [leaving, setLeaving] = useState<{ key: number; text: string } | null>(null);
  if (label !== shown.text) {
    setLeaving(shown);
    setShown({ key: shown.key + 1, text: label });
  }

  // The text box takes the width of the incoming label, so the pill glides to its new size
  const box = useRef<HTMLSpanElement>(null);
  const current = useRef<HTMLSpanElement>(null);
  const container = useRef<HTMLSpanElement>(null);
  const pill = useRef<HTMLSpanElement>(null);
  const measured = useRef(false);
  useLayoutEffect(() => {
    const b = box.current;
    const c = current.current;
    const host = container.current;
    const chip = pill.current;
    if (!b || !c || !host || !chip) return;
    let boundary = host.parentElement;
    while (boundary && boundary.clientWidth === 0) boundary = boundary.parentElement;
    const measure = () => {
      // Measure the original single-line width before constraining the visible label.
      const previousStyle = c.style.cssText;
      c.style.cssText += ";width:max-content;max-width:none;white-space:nowrap";
      const natural = c.offsetWidth + 1;
      c.style.cssText = previousStyle;
      const style = getComputedStyle(chip);
      const iconWidth = chip.querySelector(".aui-thinking-loader-clean__icon")?.getBoundingClientRect().width ?? 16;
      const parent = boundary;
      const parentStyle = parent ? getComputedStyle(parent) : null;
      const parentWidth = parent ? parent.clientWidth - parseFloat(parentStyle?.paddingLeft ?? "0") - parseFloat(parentStyle?.paddingRight ?? "0") : document.documentElement.clientWidth;
      const chrome = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight) + parseFloat(style.columnGap) + iconWidth;
      const available = Math.max(1, parentWidth - chrome);
      chip.toggleAttribute("data-wrapped", natural > available);
      if (!measured.current) {
        b.style.transition = "none";
        host.style.transition = "none";
      }
      host.style.width = `${Math.min(natural + chrome, Math.max(1, parentWidth))}px`;
      b.style.width = `${Math.min(natural, available)}px`;
      if (!measured.current) {
        b.getBoundingClientRect();
        b.style.transition = "";
        host.style.transition = "";
        measured.current = true;
      }
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(boundary ?? host);
    return () => observer.disconnect();
  }, [shown.key, size, variant, className]);

  return (
    <span ref={container} className="aui-thinking-loader-clean-container">
    <span
      ref={pill}
      className={["aui-thinking-loader-clean", className].filter(Boolean).join(" ")}
      data-size={size}
      data-variant={variant}
      data-done={done || undefined}
      role="status"
      aria-live="polite"
      aria-atomic="true"
    >
      {/* React 19 hoists this into <head> once, no matter how many loaders render */}
      <style href="aui-thinking-loader-clean" precedence="default">
        {css}
      </style>

      <span className="aui-thinking-loader-clean__icon" aria-hidden="true">
        <svg className="aui-thinking-loader-clean__spinner" viewBox="0 0 16 16">
          {RAYS.map((i) => (
            <line
              key={i}
              x1="8"
              y1="1.75"
              x2="8"
              y2="4.75"
              transform={`rotate(${i * 45} 8 8)`}
              style={{ animationDelay: `${(i - 8) * 100}ms` }}
            />
          ))}
        </svg>
        <svg className="aui-thinking-loader-clean__check" viewBox="0 0 16 16">
          <path d="M3.5 8.4 6.6 11.3 12.5 4.9" pathLength={1} />
        </svg>
      </span>

      <span ref={box} className="aui-thinking-loader-clean__text">
        {leaving && (
          <span
            key={leaving.key}
            className="aui-thinking-loader-clean__label aui-thinking-loader-clean__label--out"
            aria-hidden="true"
            onAnimationEnd={() => setLeaving(null)}
          >
            {leaving.text}
          </span>
        )}
        <span
          key={shown.key}
          ref={current}
          className={["aui-thinking-loader-clean__label", shown.key > 0 && "aui-thinking-loader-clean__label--in", !done && "aui-thinking-loader-clean__shine"].filter(Boolean).join(" ")}
          data-text={shown.text}
          title={shown.text}
        >
          {shown.text}
        </span>
      </span>
    </span>
    </span>
  );
}

const css = /* css */ `
.aui-thinking-loader-clean {
  --aui-thinking-loader-clean-ink: var(--aui-fg, rgba(0, 0, 0, 0.88));
  --aui-thinking-loader-clean-text: var(--aui-fg, rgba(0, 0, 0, 0.61));
  --aui-thinking-loader-clean-accent: var(--aui-accent, rgba(0, 96, 226, 0.765));
  --aui-thinking-loader-clean-bg: #ffffff;
  --aui-thinking-loader-clean-shadow: 0 0 0 0.5px rgba(0, 0, 0, 0.06), 0 1px 1px -1px rgba(0, 0, 0, 0.1), 0 1px 2px 0 rgba(0, 0, 0, 0.05);
  --aui-thinking-loader-clean-shine: rgba(255, 255, 255, 0.82);
  --aui-thinking-loader-clean-ease: cubic-bezier(0.22, 1, 0.36, 1);
  --aui-thinking-loader-clean-h: 32px;
  --aui-thinking-loader-clean-font: 13px;
  --aui-thinking-loader-clean-lh: 20px;
  --aui-thinking-loader-clean-icon: 16px;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  box-sizing: border-box;
  height: var(--aui-thinking-loader-clean-h);
  padding: 0 10px 0 8px;
  border-radius: 8px;
  background: var(--aui-thinking-loader-clean-bg);
  box-shadow: var(--aui-thinking-loader-clean-shadow);
  color: var(--aui-thinking-loader-clean-text);
  font-family: "Inter", "InterVariable", ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
  font-size: var(--aui-thinking-loader-clean-font);
  font-weight: 500;
  line-height: var(--aui-thinking-loader-clean-lh);
  letter-spacing: -0.003em;
  vertical-align: middle;
  -webkit-font-smoothing: antialiased;
}
.aui-thinking-loader-clean[data-size="sm"] {
  --aui-thinking-loader-clean-h: 26px;
  --aui-thinking-loader-clean-font: 12px;
  --aui-thinking-loader-clean-lh: 16px;
  --aui-thinking-loader-clean-icon: 14px;
  gap: 5px;
  padding: 0 8px 0 6px;
  border-radius: 6px;
}
.aui-thinking-loader-clean[data-variant="plain"] {
  height: auto;
  padding: 0;
  background: none;
  box-shadow: none;
}

/* Spinner and check share one square and swap with a little scale */
.aui-thinking-loader-clean__icon {
  position: relative;
  flex: none;
  width: var(--aui-thinking-loader-clean-icon);
  height: var(--aui-thinking-loader-clean-icon);
}
.aui-thinking-loader-clean__icon svg {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  overflow: visible;
  transition: opacity 240ms ease, transform 420ms var(--aui-thinking-loader-clean-ease);
}
/* Thin rays in the accent blue – they fade one after another, so the spinner turns without rotating */
.aui-thinking-loader-clean__spinner line {
  stroke: var(--aui-thinking-loader-clean-accent);
  stroke-width: 1.1;
  stroke-linecap: round;
  opacity: 0.2;
  animation: aui-thinking-loader-clean-ray 800ms linear infinite;
}
.aui-thinking-loader-clean__check {
  opacity: 0;
  transform: scale(0.6);
  fill: none;
  stroke: var(--aui-thinking-loader-clean-accent);
  stroke-width: 1.2;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.aui-thinking-loader-clean__check path {
  stroke-dasharray: 1;
  stroke-dashoffset: 1;
}
.aui-thinking-loader-clean[data-done] .aui-thinking-loader-clean__spinner {
  opacity: 0;
  transform: scale(0.6) rotate(-45deg);
}
.aui-thinking-loader-clean[data-done] .aui-thinking-loader-clean__check {
  opacity: 1;
  transform: none;
}
.aui-thinking-loader-clean[data-done] .aui-thinking-loader-clean__check path {
  animation: aui-thinking-loader-clean-draw 360ms var(--aui-thinking-loader-clean-ease) 120ms forwards;
}

/* The text box glides to the width of the incoming label; labels roll through it */
.aui-thinking-loader-clean__text {
  position: relative;
  display: block;
  height: var(--aui-thinking-loader-clean-lh);
  overflow: hidden;
  transition: width 460ms var(--aui-thinking-loader-clean-ease);
}
.aui-thinking-loader-clean__label {
  position: absolute;
  top: 0;
  left: 0;
  line-height: var(--aui-thinking-loader-clean-lh);
  white-space: nowrap;
}
.aui-thinking-loader-clean[data-done] .aui-thinking-loader-clean__label {
  color: var(--aui-thinking-loader-clean-ink);
}
.aui-thinking-loader-clean__label--in {
  animation: aui-thinking-loader-clean-in 460ms var(--aui-thinking-loader-clean-ease) both;
}
.aui-thinking-loader-clean__label--out {
  animation: aui-thinking-loader-clean-out 320ms var(--aui-thinking-loader-clean-ease) both;
}

/* A darker band sweeping through the gray label while it works */
.aui-thinking-loader-clean__shine::after {
  content: attr(data-text);
  content: attr(data-text) / "";
  position: absolute;
  inset: 0;
  white-space: nowrap;
  color: transparent;
  background: linear-gradient(90deg, transparent 38%, var(--aui-thinking-loader-clean-shine) 50%, transparent 62%) 100% 0 / 300% 100% no-repeat;
  -webkit-background-clip: text;
  background-clip: text;
  animation: aui-thinking-loader-clean-sweep 1.6s linear infinite;
  pointer-events: none;
}

@keyframes aui-thinking-loader-clean-ray {
  0% { opacity: 1; }
  100% { opacity: 0.2; }
}
@keyframes aui-thinking-loader-clean-in {
  from { opacity: 0; transform: translateY(70%); filter: blur(3px); }
  to { opacity: 1; transform: none; filter: none; }
}
@keyframes aui-thinking-loader-clean-out {
  from { opacity: 1; transform: none; filter: none; }
  to { opacity: 0; transform: translateY(-70%); filter: blur(3px); }
}
@keyframes aui-thinking-loader-clean-draw {
  to { stroke-dashoffset: 0; }
}
@keyframes aui-thinking-loader-clean-sweep {
  from { background-position: 100% 0; }
  to { background-position: 0% 0; }
}

@media (prefers-reduced-motion: reduce) {
  .aui-thinking-loader-clean *,
  .aui-thinking-loader-clean *::after {
    animation-duration: 1ms !important;
    animation-delay: 0ms !important;
    animation-iteration-count: 1 !important;
    transition-duration: 1ms !important;
  }
  .aui-thinking-loader-clean__spinner line { opacity: 0.6; }
  .aui-thinking-loader-clean__shine::after { display: none; }
  .aui-thinking-loader-clean__check path { stroke-dashoffset: 0; }
}

/* Dark mode: follows a .dark class or data-theme="dark" on any ancestor, e.g. <html> */
:where(.dark, [data-theme="dark"]) .aui-thinking-loader-clean {
  --aui-thinking-loader-clean-ink: var(--aui-fg, rgba(255, 255, 255, 0.9));
  --aui-thinking-loader-clean-text: var(--aui-fg, rgba(255, 255, 255, 0.62));
  --aui-thinking-loader-clean-accent: var(--aui-accent, #4d8dff);
  --aui-thinking-loader-clean-bg: #1c1c1e;
  --aui-thinking-loader-clean-shadow: 0 0 0 0.5px rgba(255, 255, 255, 0.1), 0 1px 2px rgba(0, 0, 0, 0.4);
  --aui-thinking-loader-clean-shine: #ffffff;
}

.aui-thinking-loader-clean-container { display: inline-block; vertical-align: middle; container-type: inline-size; max-width: 100%; min-width: 0; transition: width 460ms cubic-bezier(0.22, 1, 0.36, 1); }
.aui-thinking-loader-clean { max-width: 100%; min-width: 0; word-break: keep-all; overflow-wrap: anywhere; }
.aui-thinking-loader-clean { height: auto; min-height: var(--aui-thinking-loader-clean-h); padding-top: 4px; padding-bottom: 4px; }
.aui-thinking-loader-clean__text { min-width: 0; flex-shrink: 1; height: auto; min-height: 1.3em; }
.aui-thinking-loader-clean__label { position: relative; display: block; width: 100%; white-space: normal; }
.aui-thinking-loader-clean__label--out { position: absolute; width: 100%; }
.aui-thinking-loader-clean__shine::after { white-space: normal; }
.aui-thinking-loader-clean__demo { display: grid; justify-items: start; gap: 16px; width: 100%; max-width: 620px; min-width: 0; }
.aui-thinking-loader-clean__action { min-width: 44px; min-height: 44px; padding: 9px 14px; border: 1px solid #dedee3; border-radius: 9px; color: #252528; background: #fff; font: 500 13px/1.5 ui-sans-serif, system-ui, sans-serif; cursor: pointer; touch-action: manipulation; }
.aui-thinking-loader-clean__action:focus-visible { outline: 2px solid #567ee9; outline-offset: 3px; }
:where(.dark, [data-theme="dark"]) .aui-thinking-loader-clean__action { color: #ededed; background: #202024; border-color: #414148; }
@container (max-width: 480px) {
  .aui-thinking-loader-clean[data-wrapped] { height: auto; min-height: var(--aui-thinking-loader-clean-h); align-items: flex-start; padding-top: 8px; padding-bottom: 8px; border-radius: 8px; }
  .aui-thinking-loader-clean[data-wrapped][data-variant="plain"] { padding: 0; }
  .aui-thinking-loader-clean[data-wrapped] .aui-thinking-loader-clean__icon { margin-top: 2px; }
  .aui-thinking-loader-clean[data-wrapped] .aui-thinking-loader-clean__text { width: auto !important; flex: 1; height: auto; overflow: visible; }
  .aui-thinking-loader-clean[data-wrapped] .aui-thinking-loader-clean__label { position: relative; display: block; white-space: normal; line-height: 1.5; }
  .aui-thinking-loader-clean[data-wrapped] .aui-thinking-loader-clean__label--out { position: absolute; width: 100%; }
  .aui-thinking-loader-clean[data-wrapped] .aui-thinking-loader-clean__shine::after { white-space: normal; }
}
@media (prefers-reduced-motion: reduce) { .aui-thinking-loader-clean-container { transition: none; } }
.aui-thinking-loader-clean[data-variant="plain"] { min-height: 0; }
`;

export type ThinkingLoaderDemoVariant = "default" | "empty" | "long" | "done";

export function ThinkingLoaderDemo({ variant = "default" }: { variant?: ThinkingLoaderDemoVariant }) {
  const [done, setDone] = useState(variant === "done");
  const phases = variant === "empty" ? [] : variant === "long" ? [
    "AgentDesk 릴리스 검증을 위해 한국어 요청과 tool_call_correlation_identifier_without_spaces_20261018 기록을 대조하는 중입니다.",
    "Discord 메시지 전달과 에이전트 세션의 모든 도구 호출을 순서대로 연결하고 있습니다.",
  ] : ["요청 분석 중", "세션 기록 읽는 중", "도구 호출 확인 중", "검증 결과 정리 중"];
  return <div className="aui-thinking-loader-clean__demo">
    <ThinkingLoader phases={phases} interval={2200} loop done={done} doneLabel="AgentDesk 검증 완료" />
    <button type="button" className="aui-thinking-loader-clean__action" onClick={() => setDone(!done)}>{done ? "다시 시작" : "작업 완료"}</button>
  </div>;
}
