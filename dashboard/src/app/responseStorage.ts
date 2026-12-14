// Clear persisted server responses at the same boundary as HTTP/Query caches.
// User-authored drafts and visual preferences have separate ownership.
export function clearDashboardResponseStorage() {
  try {
    for (let index = window.sessionStorage.length - 1; index >= 0; index--) {
      const key = window.sessionStorage.key(index);
      if (key?.startsWith("stats:token-analytics:") || key?.startsWith("stats:skill-ranking:")) {
        window.sessionStorage.removeItem(key);
      }
    }
  } catch { /* Storage restrictions do not prevent authentication. */ }
}
