import type { CliProvider } from "../../types";
import type { FormData } from "./types";

export const LEGACY_ONLY_PROVIDERS: CliProvider[] = [
  "copilot",
  "antigravity",
  "api",
];

export const CLI_PROVIDERS: CliProvider[] = [
  "claude",
  "codex",
];

export const BLANK: FormData = {
  name: "",
  name_ko: "",
  name_ja: "",
  name_zh: "",
  cli_provider: "claude",
  avatar_emoji: "🤖",
  personality: "",
  prompt_content: "",
  auto_commit: false,
};
