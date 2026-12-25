import { useQuery } from "@tanstack/react-query";
import { getAgentTurnRecord, type LiveTurn } from "../../api/agentActivity";
import { SectionErrorRetry, SectionLoading } from "./AgentInfoCardSections";
import { transcriptEvents } from "./TurnTranscriptModel";
import { buildTurnToolCalls } from "./TurnTranscriptPanel";
import { TurnToolCallList } from "./TurnToolCallList";

type Tr = (ko: string, en: string) => string;

export default function AgentConversationTools({ agentId, turnId, live, tr }: { live?: LiveTurn; agentId: string; turnId: string; tr: Tr }) {
  const record = useQuery({
    queryKey: ["agent-turn-record", agentId, turnId],
    queryFn: ({ signal }) => getAgentTurnRecord(agentId, turnId, signal),
    enabled: !live,
    staleTime: Infinity,
  });
  const turn = live ?? record.data;
  if (turn) return <TurnToolCallList calls={buildTurnToolCalls(turn, transcriptEvents(turn), tr)} tr={tr} />;
  if (record.isError) {
    return (
      <SectionErrorRetry
        message={tr("도구 기록을 불러오지 못했어요.", "Could not load the tool calls.")}
        retryLabel={tr("다시 시도", "Retry")}
        onRetry={() => void record.refetch()}
      />
    );
  }
  return <SectionLoading label={tr("도구 기록을 불러오는 중이에요.", "Loading tool calls…")} />;
}
