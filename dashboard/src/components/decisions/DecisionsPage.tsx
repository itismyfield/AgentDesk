import { Inbox } from "lucide-react";
import { useCallback, useMemo } from "react";
import { PageFrame } from "../../app/PageFrame";
import type { Agent } from "../../types";
import AgentPersona from "../AgentPersona";
import { CardNote, CardSkeleton, Cap, KitCard, RowLink, StatusDot } from "../common/KitPrimitives";
import { NotConnected } from "../common/NotConnected";
import { buildTodoItems } from "../home/homeModel";
import { WORKSPACES, useProjectScope, workspaceOf } from "../projects/workspaces";

export default function DecisionsPage({ isKo, agents }: { isKo: boolean; agents: Agent[] }) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const digest = useProjectScope()?.digest;
  const groups = useMemo(() => WORKSPACES.flatMap((workspace) => {
    const items = buildTodoItems({ legacy: digest?.data?.legacy.filter((project) => workspaceOf(project) === workspace.id), tr, isKo });
    return items.length ? [{ workspace, items }] : [];
  }), [digest?.data, tr, isKo]);
  const byId = useMemo(() => new Map(agents.map((agent) => [agent.id, agent])), [agents]);

  let body;
  if (!digest?.data && !digest?.failed) body = <KitCard><CardSkeleton label={tr("결정을 불러오는 중", "Loading decisions")} /></KitCard>;
  else if (!digest.data) body = <KitCard><CardNote>{tr("결정을 불러오지 못했어요. 1분 안에 다시 읽어요.", "Could not load decisions. Reading again within a minute.")}</CardNote></KitCard>;
  else if (groups.length === 0) {
    body = (
      <NotConnected icon={Inbox} title={tr("기다리는 승인이 없어요", "Nothing is waiting for you")}>
        {tr("프로젝트가 승인을 기다리면 여기에 모여요. Discord 결정 포럼의 글은 아직 연결 전이라 포럼에서 확인해 주세요.", "Project approvals collect here. Discord Decision posts are not connected yet, so check the forum for those.")}
      </NotConnected>
    );
  } else {
    body = (
      <div className="grid max-w-3xl gap-6">
        {groups.map(({ workspace, items }) => (
          <section key={workspace.id} aria-label={workspace.label[isKo ? 0 : 1]} className="grid gap-2">
            <h2 className="m-0 text-xs font-semibold text-[var(--fg-muted)]">{workspace.label[isKo ? 0 : 1]}</h2>
            <KitCard>
              {items.map((item) => {
                const agent = item.agentId ? byId.get(item.agentId) : undefined;
                return (
                  <RowLink key={item.key} to={item.to} className="border-t border-[var(--line-soft)] first:border-t-0">
                    <StatusDot tone={item.tone} />
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-[13.5px] leading-5 text-[var(--fg)]">{item.title}</span>
                      <Cap className="block truncate">{item.detail}</Cap>
                    </span>
                    {agent ? <AgentPersona agent={agent} size={20} /> : null}
                  </RowLink>
                );
              })}
            </KitCard>
          </section>
        ))}
        <Cap>{tr("Discord 결정 포럼의 글은 아직 연결 전이에요.", "Discord Decision posts are not connected yet.")}</Cap>
      </div>
    );
  }
  const stale = digest?.failed && digest.data
    ? <p role="status" className="m-0 mb-3 text-xs text-[var(--warn-fg)]">{tr("최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh. Showing what was last read.")}</p>
    : null;
  return (
    <PageFrame testId="decisions-page" title={tr("결정", "Decisions")} description={tr("내 선택을 기다리는 일이에요. 워크스페이스를 가리지 않고 모아요.", "Choices waiting for you, from every workspace.")}>
      {stale}
      {body}
    </PageFrame>
  );
}
