export function pgTimestampToIso(value: string): string {
  return value.trim().replace(" ", "T").replace(/(\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?)([+-]\d{2})$/, "$1$2:00");
}

export function parsePgTimestamp(value: string | null | undefined): number | null {
  if (!value) return null;
  const ms = Date.parse(pgTimestampToIso(value));
  return Number.isNaN(ms) ? null : ms;
}
