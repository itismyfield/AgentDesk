import { ExternalLink } from "lucide-react";
import { useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { createCalendarEntry, deleteCalendarEntry, updateCalendarEntry, type CalendarEntry, type CalendarEntryChange } from "../../api/personal";
import { Button } from "../../kit/free/button-clean";
import { AlertDialog } from "../../kit/free/dialog-clean";
import { Switch } from "../../kit/free/switch-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { addDays, dayLabel, momentLabel, seoulDate, seoulInstant, seoulTime } from "../../lib/seoulTime";
import { Cap } from "../common/KitPrimitives";
import { useChildDraftGuard, useReportDraft } from "../../lib/useDraftLeaveGuard";
import { DiscardEditsDialog } from "../common/DiscardEditsDialog";
import { Drawer } from "../common/overlay/Drawer";
import { CALENDAR_KEY, usePersonalWrite, useRequestKey, type Tr } from "../common/personalData";
import { entryDays } from "./calendarModel";

const ERROR = "m-0 text-[13px] leading-5 text-[var(--err-fg)]";

function refusalText(reason: string | null, tr: Tr): string {
  switch (reason) {
    case "entry_revision_conflict": return tr("그사이 다른 곳에서 이 기록이 바뀌었어요. 다시 누르면 지금 내용을 기준으로 처리해요.", "This record changed elsewhere. Press again to apply your change to the current version.");
    case "entry_not_found": return tr("이미 지워진 기록이에요.", "This record is already deleted.");
    case "source_read_only": return tr("여기서는 고칠 수 없는 항목이에요.", "This item cannot be changed here.");
    case "invalid_time_range": return tr("시작과 끝을 다시 확인해 주세요.", "Check the start and end.");
    default: return tr("저장하지 못했어요. 잠시 뒤 다시 눌러 주세요.", "Could not save. Please try again shortly.");
  }
}

function initialForm(entry: CalendarEntry | undefined, day: string) {
  const span = entry && entryDays(entry);
  return {
    title: entry?.title ?? "",
    description: entry?.description ?? "",
    allDay: entry?.all_day ?? true,
    startDate: span?.first ?? day,
    endDate: entry?.ends_at ? seoulDate(entry.ends_at) : span?.last ?? day,
    startTime: entry?.starts_at ? seoulTime(entry.starts_at) : "09:00",
    endTime: entry?.ends_at ? seoulTime(entry.ends_at) : "10:00",
  };
}

type Form = ReturnType<typeof initialForm>;
type Guard = ReturnType<typeof useChildDraftGuard>;

function timesOf(form: Form): CalendarEntryChange | null {
  if (!form.startDate || !form.endDate) return null;
  if (form.allDay) {
    return form.startDate <= form.endDate ? { all_day: true, start_date: form.startDate, end_date: addDays(form.endDate, 1) } : null;
  }
  if (!form.startTime || !form.endTime) return null;
  const starts_at = seoulInstant(form.startDate, form.startTime);
  const ends_at = seoulInstant(form.endDate, form.endTime);
  return starts_at < ends_at ? { all_day: false, starts_at, ends_at } : null;
}

function EntryForm({ entry, day, tr, guard, onDone, onCancel }: { entry?: CalendarEntry; day: string; tr: Tr; guard: Guard; onDone: () => void; onCancel: () => void }) {
  const [initial] = useState(() => initialForm(entry, day));
  const [form, setForm] = useState(initial);
  const [revision, setRevision] = useState(entry?.revision ?? null);
  const keyFor = useRequestKey();
  const { send, busy, refused, dialog } = usePersonalWrite({ queryKey: CALENDAR_KEY, tr, onDone });
  const set = (change: Partial<Form>) => setForm((current) => ({ ...current, ...change }));
  useReportDraft(JSON.stringify(form) !== JSON.stringify(initial), guard.report);
  const title = form.title.trim();
  const times = timesOf(form);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!title || !times || busy) return;
    if (!entry) {
      const change = { title, description: form.description, ...times };
      const key = keyFor(change);
      send(() => createCalendarEntry(change, key));
      return;
    }
    const moved = JSON.stringify(times) !== JSON.stringify(timesOf(initial));
    const change = {
      ...(title !== initial.title && { title }),
      ...(form.description !== initial.description && { description: form.description }),
      ...(moved && times),
    };
    const base = refused?.reason === "entry_revision_conflict" ? entry.revision : revision;
    if (base === null) return;
    setRevision(base);
    send(() => updateCalendarEntry(entry.id, base, change));
  };

  return (
    <form data-testid="calendar-entry-form" onSubmit={submit} className="grid min-w-0 gap-4">
      <TextField label={tr("제목", "Title")} value={form.title} disabled={busy} onChange={(event) => set({ title: event.target.value })} autoFocus />
      <Switch label={tr("종일", "All day")} checked={form.allDay} disabled={busy} onChange={(event) => set({ allDay: event.target.checked })} />
      <div className="grid min-w-0 grid-cols-1 gap-3 sm:grid-cols-2">
        <TextField type="date" label={tr("시작 날짜", "Start date")} value={form.startDate} disabled={busy} onChange={(event) => set({ startDate: event.target.value, ...(form.endDate < event.target.value && { endDate: event.target.value }) })} />
        {form.allDay ? null : <TextField type="time" label={tr("시작 시각", "Start time")} value={form.startTime} disabled={busy} onChange={(event) => set({ startTime: event.target.value })} />}
        <TextField type="date" label={tr("끝 날짜", "End date")} value={form.endDate} disabled={busy} onChange={(event) => set({ endDate: event.target.value })} />
        {form.allDay ? null : <TextField type="time" label={tr("끝 시각", "End time")} value={form.endTime} disabled={busy} onChange={(event) => set({ endTime: event.target.value })} />}
      </div>
      {times ? null : <p role="alert" className={ERROR}>{tr("끝이 시작보다 뒤여야 해요.", "The end must be after the start.")}</p>}
      <TextArea label={tr("내용 (선택)", "Details (optional)")} value={form.description} minRows={3} disabled={busy} onChange={(event) => set({ description: event.target.value })} />
      {refused ? <p role="alert" className={ERROR}>{refusalText(refused.reason, tr)}</p> : null}
      <div className="flex flex-wrap gap-2">
        <Button type="submit" size="lg" loading={busy} disabled={!title || !times}>{tr("저장", "Save")}</Button>
        <Button variant="ghost" size="lg" disabled={busy} onClick={() => guard.confirmLeave(onCancel)}>{tr("취소", "Cancel")}</Button>
      </div>
      {dialog}
    </form>
  );
}

function readableText(entry: CalendarEntry): string {
  if (entry.source !== "google") return entry.description;
  const html = entry.description.replace(/<br\s*\/?>|<\/(?:p|li|div)>/gi, "\n");
  return new DOMParser().parseFromString(html, "text/html").body.textContent?.trim() ?? "";
}

function whenLabel(entry: CalendarEntry, isKo: boolean): string {
  if (entry.starts_at && entry.ends_at) return `${momentLabel(entry.starts_at, isKo)} – ${momentLabel(entry.ends_at, isKo)}`;
  const span = entryDays(entry);
  if (!span) return "";
  return span.first === span.last ? dayLabel(span.first, isKo) : `${dayLabel(span.first, isKo)} – ${dayLabel(span.last, isKo)}`;
}

function EntryDetail({ entry, isKo, tr, guard, onDone }: { entry: CalendarEntry; isKo: boolean; tr: Tr; guard: Guard; onDone: () => void }) {
  const [editing, setEditing] = useState(false);
  const edit = useRef<HTMLButtonElement>(null);
  const restore = useRef(false);
  useLayoutEffect(() => {
    if (editing || !restore.current) return;
    const button = edit.current;
    if (!button) {
      restore.current = false;
      return;
    }
    const focus = () => {
      if (!restore.current || !button.isConnected) return true;
      if (document.querySelector("dialog[open]")) return false;
      restore.current = false;
      button.focus({ preventScroll: true });
      return true;
    };
    if (focus()) return;
    const observer = new MutationObserver(() => {
      if (focus()) observer.disconnect();
    });
    observer.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["open"] });
    return () => observer.disconnect();
  }, [editing]);
  const finishEditing = () => { restore.current = true; setEditing(false); };
  const [asking, setAsking] = useState(false);
  const { send, busy, refused, dialog } = usePersonalWrite({ queryKey: CALENDAR_KEY, tr, onDone });
  if (editing) return <EntryForm entry={entry} day="" tr={tr} guard={guard} onDone={finishEditing} onCancel={finishEditing} />;
  const text = readableText(entry);
  const { revision } = entry;
  return (
    <div data-testid="calendar-entry-detail" className="grid min-w-0 gap-4 text-[13.5px] leading-[22px] [overflow-wrap:anywhere]">
      <div className="grid gap-0.5">
        <span>{whenLabel(entry, isKo)}</span>
        <Cap>{entry.source === "google" ? tr("구글 일정 · 여기서는 보기만 할 수 있어요", "Google event · view only") : tr("직접 쓴 기록", "Your record")}</Cap>
      </div>
      {text ? <p className="m-0 whitespace-pre-wrap">{text}</p> : null}
      {entry.url && /^https?:\/\//i.test(entry.url) ? (
        <a href={entry.url} target="_blank" rel="noopener noreferrer" className="inline-flex min-h-11 items-center gap-1.5 justify-self-start text-[13px] font-medium text-[var(--accent-fg)] hover:underline">
          {entry.source === "google" ? tr("구글 캘린더에서 열기", "Open in Google Calendar") : tr("링크 열기", "Open link")}
          <ExternalLink size={13} aria-hidden />
        </a>
      ) : null}
      {refused ? <p role="alert" className={ERROR}>{refusalText(refused.reason, tr)}</p> : null}
      {entry.editable && revision !== null ? (
        <div className="flex flex-wrap gap-2">
          <Button ref={edit} variant="secondary" size="lg" disabled={busy} onClick={() => setEditing(true)}>{tr("수정", "Edit")}</Button>
          <Button variant="destructive" size="lg" loading={busy} onClick={() => setAsking(true)}>{tr("삭제", "Delete")}</Button>
        </div>
      ) : null}
      <AlertDialog
        open={asking}
        onOpenChange={setAsking}
        danger
        title={tr("이 기록을 지울까요?", "Delete this record?")}
        description={tr("지우면 되돌릴 수 없어요.", "This cannot be undone.")}
        cancelLabel={tr("취소", "Cancel")}
        confirmLabel={tr("삭제", "Delete")}
        onConfirm={() => { if (revision !== null) send(() => deleteCalendarEntry(entry.id, revision)); }}
      />
      {dialog}
    </div>
  );
}

export function EntryDrawer({ entry, newDay, isKo, tr, onClose }: { entry?: CalendarEntry; newDay: string | null; isKo: boolean; tr: Tr; onClose: () => void }) {
  const guard = useChildDraftGuard();
  const title = entry?.title ?? tr("기록 추가", "Add a record");
  return (
    <Drawer open={Boolean(entry || newDay)} onClose={() => guard.confirmLeave(onClose)} title={title} ariaLabel={title} width="min(480px, 100vw)">
      {entry ? <EntryDetail key={entry.id} entry={entry} isKo={isKo} tr={tr} guard={guard} onDone={onClose} />
        : newDay ? <EntryForm day={newDay} tr={tr} guard={guard} onDone={onClose} onCancel={onClose} /> : null}
      <DiscardEditsDialog guard={guard} tr={tr} />
    </Drawer>
  );
}
