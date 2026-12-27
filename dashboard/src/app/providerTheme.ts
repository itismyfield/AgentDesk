const PROVIDER_LABELS: Record<string, string> = {
  claude: "Claude",
  codex: "Codex",
  gemini: "Gemini",
  copilot: "Copilot",
  antigravity: "Antigravity",
  api: "API",
};

const PROVIDER_ACCENTS: Record<string, string> = {
  claude: "var(--claude)",
  codex: "var(--codex)",
  gemini: "var(--gemini)",
  copilot: "var(--copilot)",
  antigravity: "var(--antigravity)",
  api: "var(--api)",
};

function normalizeProviderId(provider: string | null | undefined): string | null {
  if (!provider) return null;
  const normalized = provider.trim().toLowerCase();
  return normalized || null;
}

export function getProviderLabel(provider: string | null | undefined): string {
  const normalized = normalizeProviderId(provider);
  if (!normalized) return "Unknown";
  return PROVIDER_LABELS[normalized] ?? provider!.toUpperCase();
}

export function getProviderAccent(provider: string | null | undefined): string {
  const normalized = normalizeProviderId(provider);
  if (!normalized) return "var(--fg-faint)";
  return PROVIDER_ACCENTS[normalized] ?? "var(--fg-faint)";
}

export function getProviderMeta(provider: string | null | undefined) {
  return { label: getProviderLabel(provider) };
}
