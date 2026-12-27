import { useI18n, type UiLanguage } from "../../i18n";
import { useNow } from "../../lib/useNow";
import { getSystemHealthTone, type SystemHealthTone } from "../../theme/statusTokens";

interface FreshnessIndicatorProps {
  timestamp: number;
  staleAfterSeconds: number;
  criticalAfterSeconds: number;
  label: string;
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

function deriveTone(
  deltaSeconds: number,
  staleAfterSeconds: number,
  criticalAfterSeconds: number,
): SystemHealthTone {
  if (deltaSeconds >= criticalAfterSeconds) return "critical";
  if (deltaSeconds >= staleAfterSeconds) return "warning";
  return "healthy";
}

export function FreshnessIndicator({
  timestamp,
  staleAfterSeconds,
  criticalAfterSeconds,
  label,
}: FreshnessIndicatorProps) {
  const i18n = useI18n();
  const lang = i18n.__fromProvider ? i18n.language : "ko";
  const now = useNow(5_000);
  const ms = timestamp > 1e12 ? timestamp : timestamp * 1000;
  const deltaSeconds = Math.max(0, (now - ms) / 1000);
  const tone = getSystemHealthTone(deriveTone(deltaSeconds, staleAfterSeconds, criticalAfterSeconds));

  return (
    <span
      title={new Date(ms).toLocaleString(i18n.__fromProvider ? i18n.locale : undefined)}
      style={{
        display: "inline-flex",
        alignItems: "center",
        gap: 4,
        fontSize: 11,
        color: tone.text,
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
      {`${label} · ${formatRelative(deltaSeconds, lang)}`}
    </span>
  );
}
