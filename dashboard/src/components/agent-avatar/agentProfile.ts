import { localeName, type UiLanguage } from "../../i18n";
import type { Agent } from "../../types";
import { botAvatarFor, botAvatarStill, type BotAvatar } from "./botAvatar";

export function resolveAgentProfile(agentId: string, language: UiLanguage, agents: readonly Agent[] | null | undefined, roster?: Map<string, BotAvatar>) {
  const matched = agents?.find((item) => item.id === agentId || item.role_id === agentId);
  const fallback = agentId.replace(/^(?:personal|team|agent|bot)-/i, "");
  return { name: matched ? localeName(language, matched) : fallback || agentId, mark: botAvatarStill(botAvatarFor(matched?.id ?? agentId, roster)) };
}
