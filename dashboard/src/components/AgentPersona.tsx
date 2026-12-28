import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { DONE_TURN_S, type AvatarState } from "open-bot-avatar";
import type { Agent } from "../types";
import { localeName, useI18n, type UiLanguage } from "../i18n";
import AnimatedBotAvatar from "./agent-avatar/AnimatedBotAvatar";
import { avatarRoster, botAvatarBlinking, botAvatarFor, botAvatarStill } from "./agent-avatar/botAvatar";
import { useWorkspaceAgents } from "../contexts/WorkspaceContext";

export type PersonaState = "idle" | "working" | "waiting" | "stuck" | "offline";

type PersonaAgent = Pick<Agent, "id" | "name"> &
  Partial<Pick<Agent, "name_ko" | "name_ja" | "name_zh" | "status">>;

interface AgentPersonaProps {
  agent: PersonaAgent | undefined;
  state?: PersonaState;
  size?: number;
  animated?: boolean;
  className?: string;
}

const REDUCED_MOTION_QUERY = "(prefers-reduced-motion: reduce)";

function subscribeReducedMotion(onStoreChange: () => void): () => void {
  const mql = typeof window !== "undefined" ? window.matchMedia?.(REDUCED_MOTION_QUERY) : undefined;
  if (!mql?.addEventListener) return () => {};
  mql.addEventListener("change", onStoreChange);
  return () => mql.removeEventListener("change", onStoreChange);
}

function getReducedMotionSnapshot(): boolean {
  return typeof window !== "undefined" && Boolean(window.matchMedia?.(REDUCED_MOTION_QUERY).matches);
}

const AVATAR_STATE: Record<PersonaState, AvatarState> = {
  idle: "idle",
  working: "working",
  waiting: "waiting",
  stuck: "blocked",
  offline: "idle",
};

const STATE_DOT: Record<PersonaState, string> = {
  idle: "bg-[var(--th-text-muted)]",
  working: "bg-[var(--info)]",
  waiting: "bg-[var(--th-accent-warn)] animate-persona-breathe motion-reduce:animate-none",
  stuck: "bg-[var(--th-accent-danger)]",
  offline: "border border-[var(--th-text-muted)] bg-[var(--th-bg-surface)]",
};

const STATE_LABELS: Record<UiLanguage, Record<PersonaState, string>> = {
  ko: { idle: "쉬는 중", working: "작업 중", waiting: "기다림", stuck: "멈춤 의심", offline: "오프라인" },
  en: { idle: "Idle", working: "Working", waiting: "Waiting", stuck: "Suspected stall", offline: "Offline" },
  ja: { idle: "待機中", working: "作業中", waiting: "応答待ち", stuck: "停止の疑い", offline: "オフライン" },
  zh: { idle: "空闲", working: "工作中", waiting: "等待中", stuck: "疑似卡住", offline: "离线" },
};

export function personaStateFromAgent(status: Agent["status"] | undefined): PersonaState {
  if (status === "working") return "working";
  if (status === "offline") return "offline";
  return "idle";
}

export default function AgentPersona({ agent, state, size = 32, animated, className = "" }: AgentPersonaProps) {
  const rootRef = useRef<HTMLSpanElement>(null);
  const [hovered, setHovered] = useState(false);
  const [inView, setInView] = useState(true);
  const reducedMotion = useSyncExternalStore(subscribeReducedMotion, getReducedMotionSnapshot, () => false);
  const i18n = useI18n();
  const lang: UiLanguage = i18n.__fromProvider ? i18n.language : "ko";
  const resolvedState = state ?? personaStateFromAgent(agent?.status);
  const moving = resolvedState !== "idle" && resolvedState !== "offline";
  const [shownState, setShownState] = useState(resolvedState);
  const [celebrating, setCelebrating] = useState(false);
  if (shownState !== resolvedState) {
    setShownState(resolvedState);
    setCelebrating(shownState === "working" && resolvedState === "idle");
  }
  const agentKey = agent?.id ?? "agent";
  const displayName = (agent ? localeName(lang, agent) : "") || "Agent";
  const roster = useWorkspaceAgents();
  const avatar = botAvatarFor(agentKey, roster ? avatarRoster(roster) : undefined);
  const tone = avatar.color;
  const face = Math.round(size * 0.8);
  const dotSize = Math.max(6, Math.round(size * 0.2));
  const label = `${displayName} · ${STATE_LABELS[lang][resolvedState]}`;

  useEffect(() => {
    if (animated === false || resolvedState === "offline" || reducedMotion) return;
    const el = rootRef.current;
    if (!el) return;
    const ancestor = el.closest<HTMLElement>("button, a, [role='button'], [role='option']");
    const singleInAncestor = () => Boolean(ancestor && ancestor.querySelectorAll("[data-bot-avatar]").length <= 1);
    const onSelfEnter = (event: PointerEvent) => {
      if (event.pointerType === "touch") return;
      setHovered(true);
    };
    const onSelfLeave = (event: PointerEvent) => {
      if (singleInAncestor() && event.relatedTarget instanceof Node && ancestor!.contains(event.relatedTarget)) return;
      setHovered(false);
    };
    const onAncestorEnter = (event: PointerEvent) => {
      if (event.pointerType === "touch" || !singleInAncestor()) return;
      setHovered(true);
    };
    const clear = () => setHovered(false);

    el.addEventListener("pointerenter", onSelfEnter);
    el.addEventListener("pointerleave", onSelfLeave);
    el.addEventListener("pointercancel", clear);
    if (ancestor && ancestor !== el) {
      ancestor.addEventListener("pointerenter", onAncestorEnter);
      ancestor.addEventListener("pointerleave", clear);
      ancestor.addEventListener("pointercancel", clear);
    }
    return () => {
      setHovered(false);
      el.removeEventListener("pointerenter", onSelfEnter);
      el.removeEventListener("pointerleave", onSelfLeave);
      el.removeEventListener("pointercancel", clear);
      if (ancestor && ancestor !== el) {
        ancestor.removeEventListener("pointerenter", onAncestorEnter);
        ancestor.removeEventListener("pointerleave", clear);
        ancestor.removeEventListener("pointercancel", clear);
      }
    };
  }, [animated, resolvedState, reducedMotion]);

  useEffect(() => {
    if (!hovered) return;
    const clear = () => setHovered(false);
    window.addEventListener("blur", clear);
    return () => window.removeEventListener("blur", clear);
  }, [hovered]);

  useEffect(() => {
    if (!celebrating) return;
    const timer = setTimeout(() => setCelebrating(false), DONE_TURN_S * 1000);
    return () => clearTimeout(timer);
  }, [celebrating]);

  useEffect(() => {
    if (animated !== undefined || !moving || reducedMotion) {
      setInView(true);
      return;
    }
    const el = rootRef.current;
    if (!el || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry) setInView(entry.isIntersecting);
    });
    observer.observe(el);
    return () => {
      setInView(true);
      observer.disconnect();
    };
  }, [animated, moving, reducedMotion]);

  const avatarState = celebrating ? "done" : AVATAR_STATE[resolvedState];
  const isLive = animated ?? (!reducedMotion && resolvedState !== "offline" && ((moving && inView) || celebrating || hovered));
  const isStill = !isLive && (resolvedState === "offline" || animated === false || reducedMotion);
  const motionMode = isLive ? "live" : isStill ? "still" : "blink";

  return (
    <span
      ref={rootRef}
      role="img"
      aria-label={label}
      title={label}
      data-persona-state={resolvedState}
      data-persona-motion={motionMode}
      data-bot-avatar={avatar.definition.id}
      className={`relative inline-flex shrink-0 items-center justify-center rounded-full border ${className}`.trim()}
      style={{
        width: size,
        height: size,
        background: `color-mix(in srgb, ${tone} 12%, var(--th-bg-surface))`,
        borderColor: `color-mix(in srgb, ${tone} 35%, var(--th-border-subtle))`,
      }}
    >
      <span aria-hidden className={resolvedState === "offline" ? "opacity-60 grayscale" : undefined}>
        {isLive ? (
          <AnimatedBotAvatar
            avatar={avatar}
            state={avatarState}
            size={face}
            followPointer={hovered && !reducedMotion}
          />
        ) : (
          <img
            src={isStill ? botAvatarStill(avatar, avatarState) : botAvatarBlinking(avatar, agentKey)}
            alt=""
            width={face}
            height={face}
            draggable={false}
            className="pointer-events-none block select-none"
          />
        )}
      </span>
      {resolvedState === "working" ? (
        <span
          aria-hidden
          className="pointer-events-none absolute -inset-px animate-[spin_1.6s_linear_infinite] rounded-full border-2 border-transparent border-t-[var(--info)] motion-reduce:animate-none"
        />
      ) : null}
      <span
        aria-hidden
        className={`absolute right-0 bottom-0 rounded-full ring-2 ring-[var(--th-bg-surface)] ${STATE_DOT[resolvedState]}`}
        style={{ width: dotSize, height: dotSize }}
      />
    </span>
  );
}
