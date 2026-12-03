/** Formats a duration in seconds as compact localized text (e.g. "1분 30초" / "1m 30s"). */
export function formatDurationSeconds(seconds: number, isKo: boolean): string {
  const safe = Math.max(0, Math.round(seconds));
  if (safe >= 86_400) {
    const days = Math.floor(safe / 86_400);
    const hours = Math.floor((safe % 86_400) / 3_600);
    if (hours === 0) return isKo ? `${days}일` : `${days}d`;
    return isKo ? `${days}일 ${hours}시간` : `${days}d ${hours}h`;
  }
  if (safe >= 3_600) {
    const hours = Math.floor(safe / 3_600);
    const minutes = Math.floor((safe % 3_600) / 60);
    if (minutes === 0) return isKo ? `${hours}시간` : `${hours}h`;
    return isKo ? `${hours}시간 ${minutes}분` : `${hours}h ${minutes}m`;
  }
  if (safe >= 60) {
    const minutes = Math.floor(safe / 60);
    const rem = safe % 60;
    if (rem === 0) return isKo ? `${minutes}분` : `${minutes}m`;
    return isKo ? `${minutes}분 ${rem}초` : `${minutes}m ${rem}s`;
  }
  return isKo ? `${safe}초` : `${safe}s`;
}

/** Formats a duration in milliseconds, preserving sub-second precision. */
export function formatDurationMs(ms: number, isKo: boolean): string {
  if (!Number.isFinite(ms) || ms <= 0) return "0ms";
  if (ms < 1_000) return `${Math.round(ms)}ms`;
  return formatDurationSeconds(ms / 1_000, isKo);
}
