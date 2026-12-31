export const BOT_PROVIDERS = ["claude", "codex", "antigravity"] as const;
export type BotProvider = (typeof BOT_PROVIDERS)[number];

const PROVIDER_CONFIG = {
  claude: {
    label: "Claude",
    cliName: "Claude Code",
  },
  codex: {
    label: "Codex",
    cliName: "Codex CLI",
  },
  antigravity: {
    label: "Antigravity",
    cliName: "Antigravity CLI",
  },
} as const satisfies Record<BotProvider, {
  label: string;
  cliName: string;
}>;

export function providerLabel(provider: BotProvider) {
  return PROVIDER_CONFIG[provider].label;
}

export function providerCliName(provider: BotProvider) {
  return PROVIDER_CONFIG[provider].cliName;
}
