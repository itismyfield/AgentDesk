import { useCallback, useId } from "react";
import { PageFrame } from "../../app/PageFrame";
import { useShellFocus } from "../../app/shellFocus";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import type { Agent } from "../../types";
import { AGENTS_NAV_PANEL_ID, AgentsNavTabs } from "../agent-manager/AgentsNavTabs";
import { AnchorAuditDetail, useAnchorCaptions, useAnchorWarnings } from "./AnchorAuditPanel";
import { AuditWorkspace } from "./AuditWorkspace";
import { PromptAuditDetail, usePromptCaptions } from "./PromptAuditPanel";
import { useAuditSelection, type AuditTab } from "./useAuditSelection";

interface AuditPageViewProps {
  isKo: boolean;
  agents: Agent[];
  isMobileViewport: boolean;
}

export default function AuditPageView({ isKo, agents, isMobileViewport }: AuditPageViewProps) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const panelId = useId();
  const selection = useAuditSelection(agents, isMobileViewport);
  const { tab, agent, provider } = selection;
  const promptCaption = usePromptCaptions(selection.list, isKo, tr);
  const anchorCaption = useAnchorCaptions(selection.list, tr);
  const anchorWarning = useAnchorWarnings(selection.list);
  const tabs = [
    { value: "prompts" as const, label: tr("시스템 프롬프트", "System prompts") },
    { value: "anchors" as const, label: tr("메멘토 앵커", "Memento anchors") },
  ];
  const active = tabs.find((item) => item.value === tab) ?? tabs[0];
  const showTabs = !(isMobileViewport && agent);
  useShellFocus(!showTabs, "topBar");
  const detail = agent && provider ? {
    agent,
    provider,
    providers: selection.providers,
    onProvider: selection.selectProvider,
    onBack: isMobileViewport ? selection.back : undefined,
    phone: isMobileViewport,
    isKo,
    tr,
  } : null;

  return (
    <PageFrame
      testId="audit-page"
      title={tr("에이전트", "Agents")}
      actions={showTabs ? <AgentsNavTabs value="prompts" tr={tr} /> : null}
    >
      <div id={AGENTS_NAV_PANEL_ID} role={showTabs ? "tabpanel" : undefined} aria-label={tr("프롬프트·앵커", "Prompts & anchors")} className="grid min-w-0 gap-3 sm:gap-4">
        {showTabs ? (
          <div className="w-full sm:w-72" data-testid="audit-tabs">
            <SegmentedControl<AuditTab>
              kind="tabs"
              variant="tray"
              size="sm"
              fullWidth
              value={tab}
              onChange={selection.selectTab}
              aria-label={tr("볼 내용", "What to show")}
              options={tabs.map(({ value, label }) => ({ value, label, controls: panelId }))}
            />
          </div>
        ) : null}
        <section id={panelId} role={showTabs ? "tabpanel" : undefined} aria-label={active.label} data-testid={`audit-panel-${active.value}`} className="min-w-0">
          <AuditWorkspace
            selection={selection}
            phone={isMobileViewport}
            isKo={isKo}
            tr={tr}
            caption={tab === "prompts" ? promptCaption : anchorCaption}
            warning={tab === "anchors" ? anchorWarning : undefined}
          >
            {detail && tab === "prompts" ? (
              <PromptAuditDetail key={`${detail.agent.id}:${detail.provider}`} {...detail} onOpenAnchors={() => selection.selectTab("anchors")} />
            ) : null}
            {detail && tab === "anchors" ? (
              <AnchorAuditDetail
                key={`${detail.agent.id}:${detail.provider}`}
                {...detail}
                agents={agents}
                onOpenPrompts={() => selection.selectTab("prompts")}
              />
            ) : null}
          </AuditWorkspace>
        </section>
      </div>
    </PageFrame>
  );
}
