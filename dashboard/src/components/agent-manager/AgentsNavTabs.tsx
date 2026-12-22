import { useNavigate } from "react-router";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import type { Translator } from "./types";

export type AgentsNavTab = "agents" | "skills" | "prompts";

const NAV_PATH: Record<AgentsNavTab, string> = {
  agents: "/agents",
  skills: "/agents?tab=skills",
  prompts: "/agents/prompts",
};

export const AGENTS_NAV_PANEL_ID = "agents-nav-panel";

export function AgentsNavTabs({ value, onChange, tr }: {
  value: AgentsNavTab;
  onChange?: (next: AgentsNavTab) => boolean;
  tr: Translator;
}) {
  const navigate = useNavigate();
  const isMobile = useIsMobile();
  return (
    <div data-testid="agents-nav-tabs" className="flex min-w-0 flex-1 items-center sm:h-8 sm:w-80 sm:flex-none">
      <SegmentedControl<AgentsNavTab>
        kind="tabs"
        variant="tray"
        fullWidth={!isMobile}
        aria-label={tr("에이전트 화면", "Agent pages")}
        value={value}
        onChange={(next) => {
          if (next === value || onChange?.(next)) return;
          navigate(NAV_PATH[next]);
        }}
        options={[
          { value: "agents", label: tr("에이전트", "Agents"), controls: AGENTS_NAV_PANEL_ID },
          { value: "skills", label: tr("스킬", "Skills"), controls: AGENTS_NAV_PANEL_ID },
          { value: "prompts", label: tr("프롬프트·앵커", "Prompts & anchors"), controls: AGENTS_NAV_PANEL_ID },
        ]}
      />
    </div>
  );
}
