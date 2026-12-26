import { useEffect, useRef, useState, type CSSProperties } from "react";
import { useI18n, type UiLanguage } from "../../i18n";
import { useNow } from "../../lib/useNow";
import { getSystemHealthTone, type SystemHealthTone } from "../../theme/statusTokens";

interface FreshnessIndicatorProps {
  timestamp: number | string | null | undefined;
  staleAfterSeconds?: number;
  criticalAfterSeconds?: number;
  label?: string;
  emptyLabel?: string;
  tickMs?: number;
  className?: string;
  style?: CSSProperties;
  compact?: boolean;
  announceToneChange?: boolean;
}

function toMs(value: number | string | null | undefined): number | null {
  if (value == null) return null;
  if (typeof value === "number") return value > 1e12 ? value : value * 1000;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : null;
}

function formatRelative(deltaSeconds: number, lang: UiLanguage): string {
  if (deltaSeconds < 5) {
    return lang === "ko" ? "방금" : lang === "ja" ? "たった今" : lang === "zh" ? "刚刚" : "just now";
  }
  if (deltaSeconds < 60) {
    const s = Math.floor(deltaSeconds);
    return lang === "ko" ? `${s}초 전` : lang === "ja" || lang === "zh" ? `${s}秒前` : `${s}s ago`;
  }
  if (deltaSeconds < 3600) {
    const m = Math.floor(deltaSeconds / 60);
    return lang === "ko" ? `${m}분 전` : lang === "ja" ? `${m}分前` : lang === "zh" ? `${m}分钟前` : `${m}m ago`;
  }
  if (deltaSeconds < 86400) {
    const h = Math.floor(deltaSeconds / 3600);
    return lang === "ko" ? `${h}시간 전` : lang === "ja" ? `${h}時間前` : lang === "zh" ? `${h}小时前` : `${h}h ago`;
  }
  const d = Math.floor(deltaSeconds / 86400);
  return lang === "ko" ? `${d}일 전` : lang === "ja" ? `${d}日前` : lang === "zh" ? `${d}天前` : `${d}d ago`;
}

type FreshnessTone = SystemHealthTone;

function deriveTone(
  deltaSeconds: number,
  staleAfterSeconds: number,
  criticalAfterSeconds: number,
): FreshnessTone {
  if (deltaSeconds >= criticalAfterSeconds) return "critical";
  if (deltaSeconds >= staleAfterSeconds) return "warning";
  return "healthy";
}

export function FreshnessIndicator({
  timestamp,
  staleAfterSeconds = 30,
  criticalAfterSeconds = 120,
  label,
  emptyLabel = "—",
  tickMs = 5_000,
  className,
  style,
  compact = false,
  announceToneChange = false,
}: FreshnessIndicatorProps) {
  const i18n = useI18n();
  const lang: UiLanguage = i18n.__fromProvider ? i18n.language : "ko";
  const resolvedLabel = label ?? (lang === "ko" ? "업데이트" : lang === "ja" || lang === "zh" ? "更新" : "Updated");
  const now = useNow(tickMs, timestamp != null);

  const ms = toMs(timestamp);
  const currentTone: FreshnessTone | "empty" =
    ms == null
      ? "empty"
      : deriveTone(
          Math.max(0, (now - ms) / 1000),
          staleAfterSeconds,
          criticalAfterSeconds,
        );
  const announcedToneRef = useRef<FreshnessTone | "empty" | null>(null);
  const [liveMessage, setLiveMessage] = useState<string | null>(null);

  useEffect(() => {
    if (!announceToneChange) return;
    if (announcedToneRef.current === currentTone) return;
    announcedToneRef.current = currentTone;
    setLiveMessage(
      currentTone === "empty"
        ? emptyLabel
        : `${resolvedLabel}: ${currentTone}`,
    );
  }, [announceToneChange, currentTone, emptyLabel, resolvedLabel]);

  if (ms == null) {
    const tone = getSystemHealthTone("unknown");
    return (
      <span
        className={className}
        style={{
          display: "inline-flex",
          alignItems: "center",
          gap: 4,
          fontSize: 11,
          color: tone.text,
          ...style,
        }}
      >
        <span
          aria-hidden
          style={{ width: 6, height: 6, borderRadius: "50%", background: tone.accent }}
        />
        {emptyLabel}
        {announceToneChange ? (
          <span
            role="status"
            aria-live="polite"
            style={{ position: "absolute", width: 1, height: 1, overflow: "hidden", clip: "rect(0 0 0 0)" }}
          >
            {liveMessage}
          </span>
        ) : null}
      </span>
    );
  }

  const tone = getSystemHealthTone(currentTone as FreshnessTone);
  const deltaSeconds = Math.max(0, (now - ms) / 1000);
  const text = formatRelative(deltaSeconds, lang);

  return (
    <span
      title={new Date(ms).toLocaleString(i18n.__fromProvider ? i18n.locale : undefined)}
      className={className}
      style={{
        display: "inline-flex",
        alignItems: "center",
        gap: 4,
        fontSize: 11,
        color: tone.text,
        ...style,
      }}
    >
      <span
        aria-hidden
        style={{
          width: 6,
          height: 6,
          borderRadius: "50%",
          background: tone.accent,
          flexShrink: 0,
        }}
      />
      {compact ? text : `${resolvedLabel} · ${text}`}
      {announceToneChange ? (
        <span
          role="status"
          aria-live="polite"
          style={{ position: "absolute", width: 1, height: 1, overflow: "hidden", clip: "rect(0 0 0 0)" }}
        >
          {liveMessage}
        </span>
      ) : null}
    </span>
  );
}
