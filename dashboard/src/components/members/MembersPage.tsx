import { Users } from "lucide-react";
import { PageFrame } from "../../app/PageFrame";
import { NotConnected } from "../common/NotConnected";

export default function MembersPage({ isKo }: { isKo: boolean }) {
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  return (
    <PageFrame testId="members-page" title={tr("멤버", "Members")}>
      <NotConnected icon={Users} title={tr("사용자 목록을 아직 연결하지 않았어요", "The member list is not connected yet")}>
        {tr("연결되면 함께 쓰는 사람과 역할이 나오고, 비공개 워크스페이스와 프로젝트에 누구를 넣을지 정할 수 있어요.", "Once connected, people and roles appear here, and you can choose who sees private workspaces and projects.")}
      </NotConnected>
    </PageFrame>
  );
}
