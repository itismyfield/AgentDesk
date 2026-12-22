/** Skipped tasks are not work to finish, so they leave both sides of the ratio. */
export function progressOf({ done, total, skipped }: { done: number; total: number; skipped: number }): { ratio: number; percent: number } {
  const scope = Math.max(0, total - skipped);
  const ratio = scope ? done / scope : 0;
  return { ratio, percent: Math.floor(ratio * 100) };
}
