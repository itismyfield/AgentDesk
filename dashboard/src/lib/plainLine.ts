const HASH = "(?=[0-9a-f]*[0-9])(?=[0-9a-f]*[a-f])[0-9a-f]{7,40}";
const ALONE = new RegExp(`^${HASH}$`);
const INSIDE = new RegExp(`(?:^|[^0-9A-Za-z])${HASH}(?![0-9A-Za-z])`);
const IN_BRACKETS = new RegExp(`\\s*[([](?:[^\\s()[\\]]+\\s)?\`?${HASH}\`?[)\\]]`, "g");
const WORD = /((?:커밋|commit)\s+)?`?([\w./:@%?=&#~+-]*\w)`?( 커밋)?(를|가|는|로|와)?/gi;
const WORK = /(?:^|[^A-Za-z0-9])(?:issue-|i)(\d{3,})-[\w-]+$/;
const CLOSED: Record<string, string> = { 를: "을", 가: "이", 는: "은", 로: "으로", 와: "과" };

export function plainLine(text: string): string {
  return text.replace(IN_BRACKETS, "").replace(WORD, (whole: string, before = "", word: string, after = "", particle = "") => {
    const tail = CLOSED[particle] ?? particle;
    const item = WORK.exec(word)?.[1];
    if (ALONE.test(word) || (before && /^[0-9a-f]{7,40}$/.test(word))) return `커밋${tail}`;
    if (item) return `${before}#${item} 작업${after}${tail}`;
    if (INSIDE.test(word)) return `${before}…${after}${particle}`;
    return whole.replace(/`?\bissue-(\d+)\b`?/g, "#$1");
  });
}
