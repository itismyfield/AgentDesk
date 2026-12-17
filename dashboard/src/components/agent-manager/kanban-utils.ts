export const COLUMN_DEFS = [
  { status: "backlog", labelKo: "백로그", labelEn: "Backlog" },
  { status: "ready", labelKo: "준비됨", labelEn: "Ready" },
  { status: "requested", labelKo: "준비됨", labelEn: "Ready" },
  { status: "failed", labelKo: "실패", labelEn: "Failed" },
  { status: "in_progress", labelKo: "진행 중", labelEn: "In Progress" },
  { status: "review", labelKo: "검토", labelEn: "Review" },
  { status: "qa_pending", labelKo: "QA 대기", labelEn: "QA Pending" },
  { status: "qa_in_progress", labelKo: "QA 진행", labelEn: "QA In Progress" },
  { status: "qa_failed", labelKo: "QA 실패", labelEn: "QA Failed" },
  { status: "done", labelKo: "완료", labelEn: "Done" },
];

const PG_TIMESTAMP = /^(\d{4}-\d\d-\d\d) (\d\d:\d\d:\d\d)(?:(\.\d{1,3})\d*)?([+-]\d\d)(?::?(\d\d))?$/;

/** Postgres `timestamptz::text` ("2026-11-23 10:00:00.123456+00") in the ISO form every engine parses: Safari
 * rejects the space, the bare-hour offset and more than three fraction digits. Other strings pass unchanged. */
export function toIsoTimestamp(value: string): string {
  const match = PG_TIMESTAMP.exec(value);
  if (!match) return value;
  const [, date, time, fraction = "", hours, minutes = "00"] = match;
  return `${date}T${time}${fraction && fraction.padEnd(4, "0")}${hours}:${minutes}`;
}

export function coerceTimestampMs(value: string | number | null | undefined): number | null {
  if (value == null || value === "") return null;
  if (typeof value === "number") {
    return value < 1e12 ? value * 1000 : value;
  }
  const numeric = Number(value);
  if (Number.isFinite(numeric)) {
    return numeric < 1e12 ? numeric * 1000 : numeric;
  }
  const parsed = new Date(toIsoTimestamp(value)).getTime();
  return Number.isNaN(parsed) ? null : parsed;
}

export function cardTitle(title: string): string {
  return title.replace(/\\[nrt]|[\r\n\t]+/g, " ").replace(/\s{2,}/g, " ").trim();
}
