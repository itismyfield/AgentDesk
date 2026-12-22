let sequence = 0;

export function pushEntry(state: Record<string, unknown>, url: string) {
  const { idx } = (window.history.state ?? {}) as { idx?: unknown };
  window.history.pushState({
    ...state,
    key: `adk-${Date.now().toString(36)}-${++sequence}`,
    ...(typeof idx === "number" ? { idx: idx + 1 } : {}),
  }, "", url);
}
