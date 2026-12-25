import { CheckCircle2 } from "lucide-react";
import { PageFrame } from "../../app/PageFrame";
import { NotConnected } from "../common/NotConnected";

export default function MyTasksPage({ isKo }: { isKo: boolean }) {
  const tr = (ko: string, en: string) => (isKo ? ko : en);
  return (
    <PageFrame testId="my-tasks-page" title={tr("내 작업", "My tasks")}>
      <NotConnected icon={CheckCircle2} title={tr("미리알림을 아직 연결하지 않았어요", "Reminders is not connected yet")}>
        {tr("연결되면 아이폰 미리알림에 있는 할 일이 여기에 나오고, 여기서 바꾼 내용도 폰에 반영돼요.", "Once connected, your iPhone reminders show up here and changes sync both ways.")}
      </NotConnected>
    </PageFrame>
  );
}
