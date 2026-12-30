export const BOT_PROVIDERS = ["claude", "codex", "antigravity"] as const;
export type BotProvider = (typeof BOT_PROVIDERS)[number];

const PROVIDER_CONFIG = {
  claude: {
    suffix: "cc",
    label: "Claude",
    cliName: "Claude Code",
  },
  codex: {
    suffix: "cdx",
    label: "Codex",
    cliName: "Codex CLI",
  },
  antigravity: {
    suffix: "ag",
    label: "Antigravity",
    cliName: "Antigravity CLI",
  },
} as const satisfies Record<BotProvider, {
  suffix: string;
  label: string;
  cliName: string;
}>;

export function providerSuffix(provider: BotProvider) {
  return PROVIDER_CONFIG[provider].suffix;
}

export function providerLabel(provider: BotProvider) {
  return PROVIDER_CONFIG[provider].label;
}

export function providerCliName(provider: BotProvider) {
  return PROVIDER_CONFIG[provider].cliName;
}
