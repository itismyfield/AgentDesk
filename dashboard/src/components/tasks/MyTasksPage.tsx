import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckCircle2, Plus } from "lucide-react";
import { useCallback, useState } from "react";
import { useSearchParams } from "react-router";
import { refusalReason } from "../../api/decisions";
import { listMyTasks, listOpenTasks, updateMyTask, type MyTask, type MyTaskList, type MyTaskPage, type PersonalSource } from "../../api/personal";
import { PageFrame } from "../../app/PageFrame";
import { Button } from "../../kit/free/button-clean";
import { Checkbox } from "../../kit/free/checkbox-clean";
import { SegmentedControl } from "../../kit/free/segmented-control-clean";
import { momentLabel } from "../../lib/seoulTime";
import { useNow } from "../../lib/useNow";
import { SectionErrorRetry } from "../agent-manager/AgentInfoCardSections";
import { Cap, CardNote, CardSkeleton, cn, KitCard, Row, SectionCard } from "../common/KitPrimitives";
import { NotConnected } from "../common/NotConnected";
import { GuideLink, liveQuery, SourceNotice, TASKS_KEY, useDeviceConnection, useDeviceSession, usePersonalWrite, useRefreshOnChange, type Tr } from "../common/personalData";
import { TaskDrawer } from "./TaskDrawer";
import { SyncNote, taskRefusalText } from "./taskModel";

type View = "open" | "done";

const OPEN_KEY = [...TASKS_KEY, "open"];
const MACHINE_LINE = /^[^\s:]+:\d{4}-\d{2}-\d{2}:\d+[ \t]*(?:\r?\n|$)/;
const isRefused = (error: unknown) => refusalReason(error) === "owner_required";

function ReminderNotice({ state, isKo, tr }: { state: PersonalSource; isKo: boolean; tr: Tr }) {
  if (state.status === "stale" && state.as_of) {
    const checked = momentLabel(state.as_of, isKo);
    return <SourceNotice tone="warn">{tr(`미리알림을 읽는 Mac과 연결이 끊겨 ${checked}에 확인한 목록이에요. 여기서 바꾼 내용은 Mac이 다시 연결되면 반영돼요.`, `The Mac that reads Reminders is offline. This list is from ${checked}. Changes made here are applied when it is back.`)}</SourceNotice>;
  }
  if (state.status === "unavailable") {
    return <SourceNotice tone="warn" action={<GuideLink tr={tr} />}>{tr("미리알림을 아직 한 번도 읽지 못했어요. 연동한 Mac이 켜져 있고 미리알림 접근을 허용했는지 확인해 주세요.", "Reminders has never been read. Check that the connected Mac is on and allows access to Reminders.")}</SourceNotice>;
  }
  return null;
}

function TaskRow({ task, isKo, tr, now, onOpen }: { task: MyTask; isKo: boolean; tr: Tr; now: number; onOpen: () => void }) {
  const { send, busy, refused, dialog } = usePersonalWrite({ queryKey: TASKS_KEY, tr });
  const overdue = !task.completed && task.due_at !== null && Date.parse(task.due_at) < now;
  const at = task.completed ? task.completed_at : task.due_at;
  const notes = task.notes.replace(MACHINE_LINE, "").trim();
  return (
    <Row as="li" className="items-start">
      <Checkbox
        className="pt-0.5"
        checked={task.completed}
        disabled={busy || task.sync_state === "pending"}
        aria-label={task.completed ? tr(`${task.title} 완료 취소`, `Mark ${task.title} as not done`) : tr(`${task.title} 완료`, `Mark ${task.title} as done`)}
        onChange={() => send(() => updateMyTask(task.id, task.revision, { completed: !task.completed }))}
      />
      <button type="button" onClick={onOpen} className="-my-3 grid min-h-11 min-w-0 flex-1 content-center gap-0.5 border-0 bg-transparent py-3 text-left">
        <span className={cn("text-[13.5px] leading-5 [overflow-wrap:anywhere]", task.completed ? "text-[var(--fg-muted)] line-through" : "text-[var(--fg)]")}>{task.title}</span>
        {notes ? <Cap className="truncate">{notes}</Cap> : null}
        {at ? <Cap className={cn(overdue && "text-[var(--err-fg)]")}>{task.completed ? tr(`${momentLabel(at, isKo)} 완료`, `Done ${momentLabel(at, isKo)}`) : tr(`${momentLabel(at, isKo)}까지`, `Due ${momentLabel(at, isKo)}`)}</Cap> : null}
        <SyncNote task={task} tr={tr} />
        {refused ? <span role="alert" className="text-xs leading-4 text-[var(--err-fg)]">{taskRefusalText(refused.reason, tr)}</span> : null}
      </button>
      {dialog}
    </Row>
  );
}

function TaskLists({ tasks, lists, done, isKo, tr, onOpen }: { tasks: MyTask[]; lists: readonly MyTaskList[]; done: boolean; isKo: boolean; tr: Tr; onOpen: (task: MyTask) => void }) {
  const now = useNow(60_000);
  const at = (task: MyTask) => Date.parse((done ? task.completed_at : task.due_at) ?? "") || (done ? 0 : Infinity);
  const ordered = [...tasks].sort((a, b) => (done ? at(b) - at(a) : at(a) - at(b)) || a.title.localeCompare(b.title));
  const known = new Set(lists.map((list) => list.id));
  const groups = [
    ...lists.map((list) => ({ ...list, tasks: ordered.filter((task) => task.list_id === list.id) })),
    { id: "", name: tr("목록을 찾지 못한 할 일", "Tasks without a known list"), tasks: ordered.filter((task) => !known.has(task.list_id)) },
  ].filter((group) => group.tasks.length);
  return groups.map((group) => (
    <SectionCard key={group.id} title={group.name} count={group.tasks.length}>
      <ul className="m-0 list-none border-t border-[var(--line-soft)] p-0">
        {group.tasks.map((task) => <TaskRow key={task.id} task={task} isKo={isKo} tr={tr} now={now} onOpen={() => onOpen(task)} />)}
      </ul>
    </SectionCard>
  ));
}

export default function MyTasksPage({ isKo, wsConnected }: { isKo: boolean; wsConnected: boolean }) {
  const tr = useCallback((ko: string, en: string) => (isKo ? ko : en), [isKo]);
  const [params, setParams] = useSearchParams();
  const view: View = params.get("view") === "done" ? "done" : "open";
  const [editing, setEditing] = useState<string | "new" | null>(null);
  useRefreshOnChange("my_task", TASKS_KEY);

  const client = useQueryClient();
  const open = useQuery({
    queryKey: OPEN_KEY,
    queryFn: ({ signal }) => listOpenTasks(signal).catch((error: unknown) => {
      if (isRefused(error) && !client.getQueryData<MyTaskPage | null>(OPEN_KEY)) return null;
      throw error;
    }),
    ...liveQuery(wsConnected),
  });
  const done = useInfiniteQuery({
    queryKey: [...TASKS_KEY, "done"],
    queryFn: ({ pageParam, signal }) => listMyTasks(true, pageParam, signal),
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next_cursor,
    enabled: view === "done",
    ...liveQuery(wsConnected),
  });
  const refused = open.data === null;
  const expired = isRefused(open.error);
  const session = useDeviceSession(refused || expired);
  const { connectToSee, dialog } = useDeviceConnection(tr);

  const query = view === "done" ? done : open;
  const tasks = view === "done" ? done.data?.pages.flatMap((page) => page.tasks) : open.data?.tasks;
  const lists = open.data?.lists ?? done.data?.pages[0]?.lists ?? [];
  const state = open.data?.sources.reminders ?? done.data?.pages[0]?.sources.reminders;

  let gate = null;
  if (refused && (session.isPending || (session.data?.authenticated && open.isFetching))) {
    gate = <KitCard><CardSkeleton label={tr("할 일을 불러오는 중", "Loading tasks")} /></KitCard>;
  } else if (refused && session.data?.authenticated) {
    gate = (
      <NotConnected icon={CheckCircle2} title={tr("소유자만 볼 수 있어요", "Only the owner can see this")}>
        {tr("미리알림은 개인 자료라 연동한 소유자의 기기에서만 보여요.", "Reminders are private, so they are shown only on the owner's devices.")}
      </NotConnected>
    );
  } else if (refused) {
    gate = (
      <NotConnected
        icon={CheckCircle2}
        title={tr("이 기기를 먼저 연결해 주세요", "Connect this device first")}
        action={<Button size="lg" className="mt-2" onClick={connectToSee}>{tr("이 기기 연결", "Connect this device")}</Button>}
      >
        {tr("미리알림은 개인 자료라 연결한 기기에서만 보여요. Discord DM의 버튼을 한 번 누르면 끝나요.", "Reminders are private, so they are shown only on connected devices. It takes one button in a Discord DM.")}
      </NotConnected>
    );
  } else if (state?.status === "disabled") {
    gate = (
      <NotConnected icon={CheckCircle2} title={tr("미리알림 연동이 꺼져 있어요", "Reminders is off")} action={<GuideLink tr={tr} />}>
        {tr("서버 설정에 미리알림을 읽을 Mac을 적고 서버를 다시 시작하면 할 일이 여기에 나와요.", "Add the Mac that reads Reminders to the server settings and restart the server to see tasks here.")}
      </NotConnected>
    );
  }
  return (
    <PageFrame
      testId="my-tasks-page"
      title={tr("내 작업", "My tasks")}
      description={gate ? undefined : tr("아이폰 미리알림에 있는 할 일이에요. 여기서 바꾸면 폰에도 반영돼요.", "Your iPhone reminders. Changes here reach your phone too.")}
      actions={gate ? undefined : (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <SegmentedControl<View>
            variant="tray"
            value={view}
            onChange={(next) => setParams((previous) => {
              const merged = new URLSearchParams(previous);
              if (next === "done") merged.set("view", next);
              else merged.delete("view");
              return merged;
            }, { replace: true })}
            aria-label={tr("할 일 보기", "Task view")}
            options={[{ value: "open", label: tr("할 일", "To do") }, { value: "done", label: tr("완료한 일", "Done") }]}
          />
          <Button variant="secondary" size="sm" icon={<Plus size={14} aria-hidden />} disabled={!lists.length} onClick={() => setEditing("new")}>{tr("할 일 추가", "Add a task")}</Button>
        </div>
      )}
    >
      {gate ?? <div className="grid min-w-0 max-w-3xl gap-4">
        {state ? <ReminderNotice state={state} isKo={isKo} tr={tr} /> : null}
        {expired && session.data?.authenticated === false ? (
          <SourceNotice tone="warn" action={<Button variant="secondary" size="sm" onClick={connectToSee}>{tr("이 기기 연결", "Connect this device")}</Button>}>
            {tr("기기 연결이 끝나 마지막으로 읽은 내용을 보여 드려요. 다시 연결하면 이어서 쓸 수 있어요.", "This device is no longer connected. Showing what was last read. Connect again to continue.")}
          </SourceNotice>
        ) : query.isError ? (
          <SectionErrorRetry
            message={tasks ? tr("최신 상태를 읽지 못했어요. 마지막으로 읽은 내용을 보여 드려요.", "Could not refresh. Showing what was last read.") : tr("할 일을 불러오지 못했어요.", "Could not load tasks.")}
            retryLabel={tr("다시 시도", "Retry")}
            onRetry={() => void query.refetch()}
          />
        ) : null}
        {tasks?.length ? <TaskLists tasks={tasks} lists={lists} done={view === "done"} isKo={isKo} tr={tr} onOpen={(task) => setEditing(task.id)} />
          : tasks ? state?.status === "unavailable" ? null : <KitCard><CardNote>{view === "done" ? tr("완료한 일이 없어요.", "Nothing done yet.") : tr("남은 할 일이 없어요.", "Nothing left to do.")}</CardNote></KitCard>
            : query.isError ? null : <KitCard><CardSkeleton label={tr("할 일을 불러오는 중", "Loading tasks")} /></KitCard>}
        {view === "done" && done.hasNextPage ? (
          <Button variant="secondary" size="lg" className="justify-self-start" loading={done.isFetchingNextPage} onClick={() => void done.fetchNextPage()}>{tr("더 보기", "Show more")}</Button>
        ) : null}
      </div>}
      <TaskDrawer task={tasks?.find((task) => task.id === editing)} adding={editing === "new"} lists={lists} tr={tr} onClose={() => setEditing(null)} />
      {dialog}
    </PageFrame>
  );
}
