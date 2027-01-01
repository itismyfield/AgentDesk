import { Suspense, lazy, useId, useState, type ReactNode } from "react";
import { ArrowLeft } from "lucide-react";
import type { Agent } from "../../types";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { useIsMobile } from "../common/overlay/useBreakpoint";
import type { HomeAgentState, HomeTurn } from "../home/homeModel";
import type { Translator } from "./types";
import type { AttentionReason } from "./agentsAttention";
import type { ConversationSpot } from "./agentConversationModel";
import { AgentOverlay, AgentOverlayClose } from "./AgentOverlay";
import { AgentInfoCardContent } from "./AgentInfoCardContent";
import { SectionLoading } from "./AgentInfoCardSections";
import { useAgentDetailShared, useAgentSessions, type AgentDetailShared } from "./useAgentDetailData";

const AgentConversation = lazy(() => import("./AgentConversation"));

type DetailView = "info" | "chat";

interface AgentInfoCardProps {
  agent: Agent;
  state?: HomeAgentState;
  isKo: boolean;
  locale: string;
  tr: Translator;
  onClose: () => void;
  onAgentUpdated?: () => void;
  backLabel?: string;
  actions?: ReactNode;
  shared?: AgentDetailShared;
  reasons?: AttentionReason[];
  turns?: Map<string, HomeTurn>;
  spot?: ConversationSpot | null;
  onSpotLeft?: () => void;
}

export function AgentDetailBody({ view = "info", shared: pageShared, onSpot = () => {}, ...props }: Omit<AgentInfoCardProps, "onClose" | "backLabel" | "onSpotLeft"> & {
  view?: DetailView;
  onSpot?: (spot: ConversationSpot | null) => void;
  titleId?: string;
}) {
  const { agent, locale, isKo, tr } = props;
  const own = useAgentDetailShared(!pageShared);
  const shared = pageShared ?? own;
  const { sessions, retrySessions } = useAgentSessions(agent.id, shared.bindings);
  return view === "chat" ? (
    <Suspense fallback={<div className="px-4 py-5 sm:px-5"><SectionLoading label={tr("대화를 불러오는 중이에요.", "Loading the conversation…")} /></div>}>
      <AgentConversation agent={agent} sessions={sessions?.live ?? null} spot={props.spot ?? null} onSpot={onSpot} locale={locale} isKo={isKo} tr={tr} />
    </Suspense>
  ) : (
    <AgentInfoCardContent {...props} shared={shared} sessions={sessions} retrySessions={retrySessions} />
  );
}

export default function AgentInfoCard({ onClose, backLabel, spot: arriving = null, onSpotLeft, ...props }: AgentInfoCardProps) {
  const { agent, locale, tr } = props;
  const isMobile = useIsMobile();
  const titleId = useId();
  const primaryName = localeName(locale, agent);
  const detailLabel = tr("에이전트 상세", "Agent details");
  const [view, setView] = useState<DetailView>(arriving ? "chat" : "info");
  const [opened, setOpened] = useState({ agentId: agent.id, spot: arriving });
  const [seenVisit, setSeenVisit] = useState(arriving?.visit);
  if (arriving?.visit !== seenVisit) {
    setSeenVisit(arriving?.visit);
    if (arriving) {
      setView("chat");
      setOpened({ agentId: agent.id, spot: arriving });
    }
  }
  const changeSpot = (spot: ConversationSpot | null) => {
    setOpened({ agentId: agent.id, spot });
    onSpotLeft?.();
  };
  const views = (
    <SegmentedControl<DetailView>
      variant="tray"
      size="sm"
      aria-label={tr("볼 내용", "What to show")}
      value={view}
      onChange={setView}
      options={[
        { value: "info", label: tr("정보", "Info") },
        { value: "chat", label: tr("대화", "Conversation") },
      ]}
    />
  );

  return (
    <AgentOverlay
      variant="drawer"
      ariaLabel={`${primaryName} — ${detailLabel}`}
      onClose={onClose}
      testId="agent-detail-overlay"
      flushBody={view === "chat"}
      header={
        isMobile ? (
          <div className="flex min-h-11 items-center gap-2">
            <Button variant="secondary" size="md" icon={<ArrowLeft size={15} aria-hidden />} onClick={onClose} data-autofocus>
              {backLabel ?? tr("돌아가기", "Back")}
            </Button>
            <span className="ml-auto">{views}</span>
          </div>
        ) : (
          <div className="flex min-h-8 items-center justify-between gap-3">
            {views}
            <AgentOverlayClose label={tr("상세 닫기", "Close details")} onClick={onClose} />
          </div>
        )
      }
    >
      <AgentDetailBody key={agent.id} {...props} spot={opened.agentId === agent.id ? opened.spot : null} onSpot={changeSpot} view={view} titleId={titleId} />
    </AgentOverlay>
  );
}
