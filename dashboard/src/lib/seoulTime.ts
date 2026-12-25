const DATE = new Intl.DateTimeFormat("en-CA", { timeZone: "Asia/Seoul", year: "numeric", month: "2-digit", day: "2-digit" });
const TIME = new Intl.DateTimeFormat("en-GB", { timeZone: "Asia/Seoul", hour: "2-digit", minute: "2-digit", hourCycle: "h23" });

export const seoulDate = (at: string | number | Date) => DATE.format(new Date(at));
export const seoulTime = (at: string | number | Date) => TIME.format(new Date(at));
export const seoulInstant = (date: string, time: string) => new Date(`${date}T${time}:00+09:00`).toISOString();

export function addDays(date: string, days: number): string {
  const at = new Date(`${date}T00:00:00Z`);
  at.setUTCDate(at.getUTCDate() + days);
  return at.toISOString().slice(0, 10);
}

export function dayLabel(date: string, isKo: boolean): string {
  return new Date(`${date}T00:00:00Z`).toLocaleDateString(isKo ? "ko-KR" : "en-US", { timeZone: "UTC", month: "long", day: "numeric" });
}

export function momentLabel(at: string, isKo: boolean): string {
  return new Date(at).toLocaleString(isKo ? "ko-KR" : "en-US", { timeZone: "Asia/Seoul", month: "long", day: "numeric", hour: "numeric", minute: "2-digit" });
}
