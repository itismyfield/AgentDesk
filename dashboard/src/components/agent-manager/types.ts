import type { Agent } from "../../types";

export type Translator = (ko: string, en: string) => string;

export interface AgentManagerProps {
  agents: Agent[];
  onAgentsChange: () => void;
}

export interface FormData {
  name: string;
  name_ko: string;
  name_ja: string;
  name_zh: string;
  cli_provider: import("../../types").CliProvider;
  avatar_emoji: string;
  personality: string;
  prompt_content: string;
  auto_commit: boolean;
}
