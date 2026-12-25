import { PageFrame } from "../../app/PageFrame";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardNote, CardSkeleton, Chip, KitCard, Row } from "../common/KitPrimitives";
import { useUsers } from "../projects/projectQueries";

export default function MembersPage({ isKo }: { isKo: boolean }) {
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  const query = useUsers();
  return (
    <PageFrame testId="members-page" title={tr("멤버", "Members")} description={tr("이 대시보드를 함께 쓰는 사람이에요.", "The people who share this dashboard.")}>
      <div className="grid min-w-0 max-w-3xl gap-4">
        {query.isError ? (
          <SectionErrorRetry
            message={query.data ? tr("최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh. Showing what was last read.") : tr("멤버를 불러오지 못했어요.", "Could not load members.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={() => void query.refetch()}
          />
        ) : null}
        {query.data ? (
          <KitCard as="section" aria-label={tr("멤버 목록", "Member list")}>
            {query.data.length === 0 ? <CardNote>{tr("등록된 멤버가 없어요.", "No members yet.")}</CardNote> : null}
            {query.data.map((user) => (
              <Row key={user.id} data-user-id={user.id}>
                <span aria-hidden className="grid size-7 shrink-0 place-items-center rounded-full text-xs font-semibold text-white" style={{ background: user.color }}>{[...user.name][0]}</span>
                <span className="grid min-w-0 flex-1">
                  <span className="truncate text-[13.5px] leading-5 text-[var(--fg)]">{user.name}</span>
                  <Cap className="truncate">{user.discord_user_id ? tr("Discord와 연결됨", "Linked to Discord") : tr("Discord와 연결되지 않음", "Not linked to Discord")}</Cap>
                </span>
                <Chip tone={user.role === "owner" ? "accent" : "neutral"}>{user.role === "owner" ? tr("소유자", "Owner") : tr("멤버", "Member")}</Chip>
              </Row>
            ))}
          </KitCard>
        ) : query.isError ? null : <KitCard><CardSkeleton label={tr("멤버를 불러오는 중", "Loading members")} /></KitCard>}
      </div>
    </PageFrame>
  );
}
