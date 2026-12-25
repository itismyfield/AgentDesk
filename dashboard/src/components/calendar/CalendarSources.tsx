import type { CalendarSourceName, PersonalSource } from "../../api/personal";
import { Button } from "../../kit/free/button-clean";
import { momentLabel } from "../../lib/seoulTime";
import { GuideLink, SourceNotice, useDeviceConnection, useDeviceSession, type Tr } from "../common/personalData";

export const SOURCE_COLOR: Record<CalendarSourceName, string> = { release_note: "var(--accent)", google: "var(--ok)", manual: "var(--warn)" };

export function sourceName(source: CalendarSourceName, tr: Tr): string {
  switch (source) {
    case "manual": return tr("직접 쓴 기록", "Your records");
    case "google": return tr("구글 일정", "Google events");
    case "release_note": return tr("릴리스 노트", "Release notes");
  }
}

function googleProblem(reason: string | undefined, tr: Tr): string {
  switch (reason) {
    case "google_auth_unavailable": return tr("서버에 넣어 둔 구글 읽기 권한을 확인해 주세요.", "Check the Google read-only authorization on the server.");
    case "google_invalid_response": return tr("구글이 읽을 수 없는 응답을 보냈어요.", "Google sent an unreadable response.");
    case "google_rebuilding": return tr("일정을 처음부터 다시 읽고 있어요.", "Events are being read again from the start.");
    default: return tr("구글에 연결하지 못했어요.", "Google could not be reached.");
  }
}

function RestrictedNotice({ tr }: { tr: Tr }) {
  const session = useDeviceSession();
  const { connectToSee, dialog } = useDeviceConnection(tr);
  let notice = null;
  if (session.data?.authenticated) {
    notice = <SourceNotice tone="neutral">{tr("구글 일정은 연동한 소유자의 기기에서만 보여요.", "Google events are shown only on the owner's devices.")}</SourceNotice>;
  } else if (!session.isPending) {
    notice = (
      <SourceNotice tone="neutral" action={<Button variant="secondary" size="sm" onClick={connectToSee}>{tr("이 기기 연결", "Connect this device")}</Button>}>
        {tr("이 기기를 연결하면 내 구글 일정도 볼 수 있어요.", "Connect this device to see your Google events.")}
      </SourceNotice>
    );
  }
  return <>{notice}{dialog}</>;
}

export function GoogleNotice({ state, isKo, tr }: { state: PersonalSource; isKo: boolean; tr: Tr }) {
  const checked = state.as_of ? momentLabel(state.as_of, isKo) : "";
  const reason = state.error?.reason;
  switch (state.status) {
    case "ok":
      return <SourceNotice tone="ok">{tr(`구글 일정은 ${checked}에 확인했어요.`, `Google events were checked ${checked}.`)}</SourceNotice>;
    case "stale":
      return <SourceNotice tone="warn">{tr(`구글 일정은 ${checked}에 확인한 값이에요. ${googleProblem(reason, tr)}`, `Google events are from ${checked}. ${googleProblem(reason, tr)}`)}</SourceNotice>;
    case "unavailable":
      return reason === "google_not_synced"
        ? <SourceNotice tone="info">{tr("구글 일정을 처음 읽고 있어요. 다 읽으면 달력에 나와요.", "Reading Google events for the first time. They will appear on the calendar.")}</SourceNotice>
        : <SourceNotice tone="warn">{tr(`구글 일정을 아직 한 번도 읽지 못했어요. ${googleProblem(reason, tr)}`, `Google events have never been read. ${googleProblem(reason, tr)}`)}</SourceNotice>;
    case "disabled":
      return (
        <SourceNotice tone="neutral" action={<GuideLink tr={tr} />}>
          {tr("구글 캘린더 연동이 꺼져 있어요. 서버 설정에 구글 캘린더를 적고 서버를 다시 시작하면 일정이 나와요.", "Google Calendar is off. Add it to the server settings and restart the server to see events.")}
        </SourceNotice>
      );
    case "restricted":
      return <RestrictedNotice tr={tr} />;
  }
}
