export function clearDashboardResponseStorage() {
  try {
    for (let index = window.sessionStorage.length - 1; index >= 0; index--) {
      const key = window.sessionStorage.key(index);
      if (key?.startsWith("stats:token-analytics:") || key?.startsWith("stats:skill-ranking:")) {
        window.sessionStorage.removeItem(key);
      }
    }
  } catch { }
}
