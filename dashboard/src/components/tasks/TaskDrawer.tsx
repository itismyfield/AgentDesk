import { useRef, useState, type FormEvent, type RefObject } from "react";
import { createMyTask, deleteMyTask, updateMyTask, type MyTask, type MyTaskList } from "../../api/personal";
import { Button } from "../../kit/free/button-clean";
import { AlertDialog } from "../../kit/free/dialog-clean";
import { Select } from "../../kit/free/select-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { seoulDate, seoulInstant, seoulTime } from "../../lib/seoulTime";
import { useChildDraftGuard, useReportDraft } from "../../lib/useDraftLeaveGuard";
import { DiscardEditsDialog } from "../common/DiscardEditsDialog";
import { Drawer } from "../common/overlay/Drawer";
import { TASKS_KEY, usePersonalWrite, useRequestKey, type Tr } from "../common/personalData";
import { SyncNote, taskRefusalText } from "./taskModel";

function initialForm(task: MyTask | undefined, lists: readonly MyTaskList[]) {
  return {
    title: task?.title ?? "",
    notes: task?.notes ?? "",
    listId: task?.list_id ?? lists[0]?.id ?? "",
    date: task?.due_at ? seoulDate(task.due_at) : "",
    time: task?.due_at ? seoulTime(task.due_at) : "09:00",
  };
}

type Form = ReturnType<typeof initialForm>;

const dueOf = (form: Form) => form.date ? seoulInstant(form.date, form.time || "09:00") : null;

function TaskForm({ ref, task, lists, tr, report, onDone }: { ref: RefObject<HTMLFormElement | null>; task?: MyTask; lists: readonly MyTaskList[]; tr: Tr; report: (dirty: boolean) => void; onDone: () => void }) {
  const [initial] = useState(() => initialForm(task, lists));
  const [form, setForm] = useState(initial);
  const [revision, setRevision] = useState(task?.revision ?? 0);
  const [asking, setAsking] = useState(false);
  const keyFor = useRequestKey();
  const { send, busy, refused, dialog } = usePersonalWrite({ queryKey: TASKS_KEY, tr, onDone });
  const set = (change: Partial<Form>) => setForm((current) => ({ ...current, ...change }));
  useReportDraft(JSON.stringify(form) !== JSON.stringify(initial), report);
  const title = form.title.trim();
  const due_at = dueOf(form);
  const waiting = task?.sync_state === "pending";
  const locked = busy || waiting;

  const currentRevision = () => {
    const base = task && refused?.reason === "task_revision_conflict" ? task.revision : revision;
    setRevision(base);
    return base;
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!title || !form.listId || locked) return;
    if (!task) {
      const change = { title, notes: form.notes, list_id: form.listId, due_at };
      const key = keyFor(change);
      send(() => createMyTask(change, key));
      return;
    }
    const change = {
      ...(title !== initial.title && { title }),
      ...(form.notes !== initial.notes && { notes: form.notes }),
      ...(form.listId !== initial.listId && { list_id: form.listId }),
      ...(due_at !== dueOf(initial) && { due_at }),
    };
    const base = currentRevision();
    send(() => updateMyTask(task.id, base, change));
  };

  return (
    <form ref={ref} data-testid="my-task-form" onSubmit={submit} className="grid min-w-0 gap-4">
      {task ? <SyncNote task={task} tr={tr} /> : null}
      <TextField label={tr("할 일", "Task")} value={form.title} disabled={locked} onChange={(event) => set({ title: event.target.value })} autoFocus={!task} />
      <Select label={tr("목록", "List")} value={form.listId} disabled={locked} onChange={(listId) => set({ listId })} options={lists.map((list) => ({ value: list.id, label: list.name }))} />
      <div className="grid min-w-0 grid-cols-1 gap-3 sm:grid-cols-2">
        <TextField type="date" label={tr("마감 날짜 (선택)", "Due date (optional)")} value={form.date} disabled={locked} onChange={(event) => set({ date: event.target.value })} />
        {form.date ? <TextField type="time" label={tr("마감 시각", "Due time")} value={form.time} disabled={locked} onChange={(event) => set({ time: event.target.value })} /> : null}
      </div>
      <TextArea label={tr("메모 (선택)", "Notes (optional)")} value={form.notes} minRows={3} disabled={locked} onChange={(event) => set({ notes: event.target.value })} />
      {refused ? <p role="alert" className="m-0 text-[13px] leading-5 text-[var(--err-fg)]">{taskRefusalText(refused.reason, tr)}</p> : null}
      <div className="flex flex-wrap gap-2">
        <Button type="submit" size="lg" loading={busy} disabled={!title || !form.listId || waiting}>{tr("저장", "Save")}</Button>
        {task ? <Button variant="destructive" size="lg" disabled={locked} onClick={() => setAsking(true)}>{tr("삭제", "Delete")}</Button> : null}
      </div>
      <AlertDialog
        open={asking}
        onOpenChange={setAsking}
        danger
        title={tr("이 할 일을 지울까요?", "Delete this task?")}
        description={tr("미리알림 앱에서도 지워지고 되돌릴 수 없어요.", "It is also deleted in Reminders and cannot be undone.")}
        cancelLabel={tr("취소", "Cancel")}
        confirmLabel={tr("삭제", "Delete")}
        onConfirm={() => {
          if (!task) return;
          const base = currentRevision();
          send(() => deleteMyTask(task.id, base));
        }}
      />
      {dialog}
    </form>
  );
}

export function TaskDrawer({ task, adding, lists, tr, onClose }: { task?: MyTask; adding: boolean; lists: readonly MyTaskList[]; tr: Tr; onClose: () => void }) {
  const form = useRef<HTMLFormElement>(null);
  const guard = useChildDraftGuard();
  const close = () => {
    const inner = form.current?.querySelector<HTMLElement>('[role="combobox"][aria-expanded="true"], dialog[open]');
    if (!inner) guard.confirmLeave(onClose);
    else if (inner.matches("dialog")) inner.dispatchEvent(new Event("cancel", { cancelable: true }));
    else inner.click();
  };
  const title = task ? tr("할 일 수정", "Edit task") : tr("할 일 추가", "Add a task");
  return (
    <Drawer open={Boolean(task) || adding} onClose={close} title={title} ariaLabel={title} width="min(480px, 100vw)">
      <TaskForm ref={form} key={task?.id ?? "new"} task={task} lists={lists} tr={tr} report={guard.report} onDone={onClose} />
      <DiscardEditsDialog guard={guard} tr={tr} />
    </Drawer>
  );
}
