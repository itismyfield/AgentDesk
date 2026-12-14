export interface StatusTone {
  accent: string;
  bg: string;
  text: string;
}

// Labels follow the active theme; fixed accents remain usable for alpha borders and dots.
export const SYSTEM_HEALTH_TONES = {
  healthy: {
    accent: "#22c55e",
    bg: "var(--th-badge-emerald-bg)",
    text: "var(--th-badge-emerald-text)",
  },
  warning: {
    accent: "#f59e0b",
    bg: "var(--th-badge-amber-bg)",
    text: "var(--th-badge-amber-text)",
  },
  critical: {
    accent: "#ef4444",
    bg: "color-mix(in oklch, var(--err) 14%, var(--th-bg-surface) 86%)",
    text: "color-mix(in oklch, var(--err) 70%, var(--th-text-primary) 30%)",
  },
  idle: {
    accent: "#64748b",
    bg: "var(--th-overlay-medium)",
    text: "var(--th-text-secondary)",
  },
  info: {
    accent: "#0ea5e9",
    bg: "var(--th-badge-sky-bg)",
    text: "var(--th-badge-sky-text)",
  },
  unknown: {
    accent: "#6b7280",
    bg: "var(--th-overlay-medium)",
    text: "var(--th-text-secondary)",
  },
} satisfies Record<string, StatusTone>;

export type SystemHealthTone = keyof typeof SYSTEM_HEALTH_TONES;

export function getSystemHealthTone(tone: SystemHealthTone | string): StatusTone {
  return (
    (SYSTEM_HEALTH_TONES as Record<string, StatusTone>)[tone] ??
    SYSTEM_HEALTH_TONES.unknown
  );
}
