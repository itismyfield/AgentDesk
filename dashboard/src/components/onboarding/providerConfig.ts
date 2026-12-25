export const BOT_PROVIDERS = ["claude", "codex", "antigravity"] as const;
export type BotProvider = (typeof BOT_PROVIDERS)[number];

const PROVIDER_CONFIG = {
  claude: {
    suffix: "cc",
    label: "Claude",
    cliName: "Claude Code",
    installHintKo: "설치: npm install -g @anthropic-ai/claude-code",
    installHintEn: "Install: npm install -g @anthropic-ai/claude-code",
    loginHintKo: "로그인: claude login",
    loginHintEn: "Login: claude login",
    loginCommand: "claude login",
  },
  codex: {
    suffix: "cdx",
    label: "Codex",
    cliName: "Codex CLI",
    installHintKo: "설치: npm install -g @openai/codex",
    installHintEn: "Install: npm install -g @openai/codex",
    loginHintKo: "로그인: codex login",
    loginHintEn: "Login: codex login",
    loginCommand: "codex login",
  },
  antigravity: {
    suffix: "ag",
    label: "Antigravity",
    cliName: "Antigravity CLI",
    installHintKo: "설치: curl -fsSL https://antigravity.google/cli/install.sh | bash",
    installHintEn: "Install: curl -fsSL https://antigravity.google/cli/install.sh | bash",
    loginHintKo: "로그인: agy login",
    loginHintEn: "Login: agy login",
    loginCommand: "agy login",
  },
} as const satisfies Record<BotProvider, {
  suffix: string;
  label: string;
  cliName: string;
  installHintKo: string;
  installHintEn: string;
  loginHintKo: string;
  loginHintEn: string;
  loginCommand: string;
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

export function providerInstallHint(provider: BotProvider, isKo: boolean) {
  const config = PROVIDER_CONFIG[provider];
  return isKo ? config.installHintKo : config.installHintEn;
}

export function providerLoginHint(provider: BotProvider, isKo: boolean) {
  const config = PROVIDER_CONFIG[provider];
  return isKo ? config.loginHintKo : config.loginHintEn;
}

export function providerLoginCommand(provider: BotProvider) {
  return PROVIDER_CONFIG[provider].loginCommand;
}
