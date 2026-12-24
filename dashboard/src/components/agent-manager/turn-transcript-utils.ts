import { parsePgTimestamp } from "../../lib/pgTimestamp";

export function parseTranscriptDate(value: string | null | undefined): Date | null {
  const ms = parsePgTimestamp(value);
  return ms === null ? null : new Date(ms);
}

export function formatTranscriptTimestamp(value: string, isKo: boolean): string {
  const parsed = parseTranscriptDate(value);
  if (!parsed) return value;
  return parsed.toLocaleString(isKo ? "ko-KR" : "en-US", {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function normalizeActiveEventIndex(
  activeIndex: number | null,
  eventCount: number,
): number | null {
  if (eventCount <= 0) return null;
  if (activeIndex == null || activeIndex < 0) return 0;
  return Math.min(activeIndex, eventCount - 1);
}
