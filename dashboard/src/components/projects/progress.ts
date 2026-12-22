export function progressOf({ done, total, skipped }: { done: number; total: number; skipped: number }): { scope: number; ratio: number; percent: number } {
  const scope = Math.max(0, total - skipped);
  return { scope, ratio: scope ? done / scope : 0, percent: scope ? Math.floor((done * 100) / scope) : 0 };
}
