import { useState } from "react";
import type * as api from "../../api";
import type { Agent, DispatchedSession } from "../../types";
import type { DiscordBinding } from "../../api/client";
import { Button } from "../../kit/free/button-clean";
import { Cap } from "../common/KitPrimitives";
import { SessionState } from "./AgentInfoProfileSections";
import type { Translator } from "./types";
import {
  AgentDetailSection,
  DETAIL_LIST_CLASS,
  DETAIL_ROW_CLASS,
  DiscordDeepLinkChip,
  DiscordSummaryLabel,
  SectionEmpty,
  SectionErrorRetry,
  SectionLoading,
  type DetailFold,
} from "./AgentInfoCardSections";
import { bindingSourceLabel, inferBindingSource, sessionChannelId } from "./AgentInfoCardModel";
import type { Read } from "./useAgentDetailData";
import {
  extractRawChannelSnowflake,
  describeDiscordTarget,
  describeDispatchedSession,
  formatDiscordSummary,
} from "./discord-routing";

type ChannelLookup = (channelId: string | null | undefined) => api.DiscordChannelInfo | null;
type ParentLookup = (channelInfo: api.DiscordChannelInfo | null | undefined) => api.DiscordChannelInfo | null;

const FINISHED_PAGE = 20;

export function AgentConnectionSection({ tr, fold, summary, bindings, sessions, resolveChannel, resolveParent, onRetrySessions }: {
  tr: Translator;
  fold: DetailFold;
  summary: string;
  bindings: DiscordBinding[];
  sessions: Read<{ live: DispatchedSession[]; finished: DispatchedSession[] }>;
  resolveChannel: ChannelLookup;
  resolveParent: ParentLookup;
  onRetrySessions?: () => void;
}) {
  const [shown, setShown] = useState(0);
  const live = sessions?.live ?? [];
  const finished = sessions?.finished ?? [];
  const rest = finished.length - shown;

  const sessionRow = (session: DispatchedSession, open: boolean) => {
    const channelInfo = open ? resolveChannel(sessionChannelId(session)) : null;
    const target = describeDispatchedSession(session, channelInfo, resolveParent(channelInfo));
    return (
      <li key={session.id} className={DETAIL_ROW_CLASS}>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-center gap-1">
            <DiscordSummaryLabel summary={target} shortenIdWith={tr("#채널", "#channel")} />
            <DiscordDeepLinkChip deepLink={target.deepLink} label={tr("앱", "App")} />
          </div>
          <div className="mt-0.5 truncate text-xs text-(--fg-muted)">{session.session_info || session.model || "AgentDesk session"}</div>
        </div>
        <SessionState session={session} tr={tr} open={open} />
      </li>
    );
  };

  return (
    <AgentDetailSection title={tr("연결", "Connections")} summary={summary} fold={fold} testId="agent-detail-connections">
      {bindings.length > 0 ? <Cap>{tr("Discord 채널", "Discord channels")}</Cap> : null}
      {bindings.length > 0 ? (
        <ul className={DETAIL_LIST_CLASS}>
          {bindings.map((binding) => {
            const source = inferBindingSource(binding);
            const channelInfo = resolveChannel(binding.channelId);
            const target = describeDiscordTarget(binding.channelId, channelInfo, resolveParent(channelInfo));
            const counterInfo = resolveChannel(binding.counterModelChannelId ?? null);
            const counter = binding.counterModelChannelId && binding.counterModelChannelId !== binding.channelId
              ? describeDiscordTarget(binding.counterModelChannelId, counterInfo, resolveParent(counterInfo))
              : null;
            const counterRawId = counter ? extractRawChannelSnowflake(counter.title) : null;
            return (
              <li key={`${binding.channelId}:${source}`} className={`${DETAIL_ROW_CLASS} items-center`}>
                <div className="min-w-0 flex-1">
                  <div className="flex min-w-0 items-center gap-1">
                    <DiscordSummaryLabel summary={target} shortenIdWith={tr("#채널", "#channel")} />
                    <DiscordDeepLinkChip deepLink={target.deepLink} label={tr("앱", "App")} />
                  </div>
                  {counter ? (
                    <div className="mt-0.5 truncate text-xs text-(--fg-muted)">
                      counter:{" "}
                      {counterRawId ? (
                        <span className="font-mono text-xs" title={counterRawId}>
                          {`${tr("#채널", "#channel")} · ...${counterRawId.slice(-6)}`}
                        </span>
                      ) : (
                        formatDiscordSummary(counter)
                      )}
                    </div>
                  ) : null}
                </div>
                <Cap className="shrink-0">{bindingSourceLabel(source)}</Cap>
              </li>
            );
          })}
        </ul>
      ) : null}
      {sessions === undefined ? (
        <SectionLoading label={tr("불러오는 중...", "Loading...")} />
      ) : sessions === null ? (
        <SectionErrorRetry
          message={tr("세션을 불러오지 못했어요", "Could not load sessions")}
          retryLabel={tr("다시 시도", "Retry")}
          onRetry={onRetrySessions}
        />
      ) : live.length === 0 ? (
        <SectionEmpty>{tr("지금 열린 세션이 없어요", "No open sessions right now")}</SectionEmpty>
      ) : (
        <>
          <Cap className="mt-1">{tr("열린 세션", "Open sessions")}</Cap>
          <ul className={DETAIL_LIST_CLASS}>{live.map((session) => sessionRow(session, true))}</ul>
        </>
      )}
      {finished.length > 0 && shown > 0 ? (
        <>
          <Cap>{tr(`끝난 세션 ${finished.length}개`, `${finished.length} finished sessions`)}</Cap>
          <ul className={DETAIL_LIST_CLASS} data-testid="agent-detail-finished">
            {finished.slice(0, shown).map((session) => sessionRow(session, false))}
          </ul>
        </>
      ) : null}
      {finished.length > 0 ? (
        <div className="flex flex-wrap gap-1.5">
          {rest > 0 ? (
            <Button variant="ghost" size="sm" className="-ml-2" onClick={() => setShown((count) => count + FINISHED_PAGE)}>
              {shown === 0
                ? tr(`끝난 세션 ${finished.length}개`, `${finished.length} finished sessions`)
                : tr(`${Math.min(FINISHED_PAGE, rest)}개 더 보기 · 남은 ${rest}개`, `Show ${Math.min(FINISHED_PAGE, rest)} more · ${rest} left`)}
            </Button>
          ) : null}
          {shown > 0 ? (
            <Button variant="ghost" size="sm" onClick={() => setShown(0)}>{tr("끝난 세션 접기", "Hide finished sessions")}</Button>
          ) : null}
        </div>
      ) : null}
    </AgentDetailSection>
  );
}

export function AgentSourceSection({ agent, tr, fold, roleMap }: { agent: Agent; tr: Translator; fold: DetailFold; roleMap: boolean }) {
  const rows = [
    { label: tr("에이전트 ID", "Agent ID"), value: agent.id },
    { label: tr("이름", "Name"), value: agent.name },
    ...(agent.role_id ? [{ label: tr("역할 ID", "Role ID"), value: agent.role_id }] : []),
  ];
  return (
    <AgentDetailSection title={tr("원본", "Source of truth")} fold={fold} testId="agent-detail-source">
      <dl className="m-0 grid min-w-0 grid-cols-[5.5rem_minmax(0,1fr)] gap-x-3 gap-y-1 text-[13px] leading-6">
        {rows.map((row) => (
          <div key={row.label} className="contents">
            <dt className="text-(--fg-muted)">{row.label}</dt>
            <dd className="m-0 min-w-0 break-all font-mono text-xs leading-6 text-(--fg)">{row.value}</dd>
          </div>
        ))}
      </dl>
      {roleMap ? (
        <Cap>{tr("Discord 경로는 role_map을 먼저 따라요.", "Discord routes follow role_map first.")}</Cap>
      ) : null}
    </AgentDetailSection>
  );
}
