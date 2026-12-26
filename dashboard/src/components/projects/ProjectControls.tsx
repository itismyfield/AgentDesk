import { onlineManager, useMutation, useQueryClient } from "@tanstack/react-query";
import { useState, useSyncExternalStore } from "react";
import { refusalReason } from "../../api/decisions";
import { ApiRequestError } from "../../api/httpClient";
import { changeProject, getProjectItem, type Project, type ProjectChange } from "../../api/projects";
import { Button } from "../../kit/free/button-clean";
import { plainLine } from "../../lib/plainLine";
import { seoulTime } from "../../lib/seoulTime";
import { AgentDetailSection } from "../agent-manager/AgentInfoCardSections";
import { ConnectDeviceDialog } from "../decisions/ConnectDeviceDialog";
import { ExistingItem, inputClass, ProjectItemForm } from "./ProjectItemForm";
import { boardKey, itemKey, olderProject, projectKey, refreshProject } from "./projectQueries";
import { itemState, projectPath, projectState, type Tr } from "./projectView";

type Attempt = { before: Project; change: ProjectChange };
const subscribe = (listener: () => void) => onlineManager.subscribe(listener);
const stopping = ({ kind }: ProjectChange) => kind === "immediate" || kind === "finish";

function sameDefinition(p: Project, before: Project) {
  return p.id === before.id && p.pipeline_revision === before.pipeline_revision && p.revision === before.revision;
}

async function reflected({ before, change }: Attempt, p: Project) {
  if (p.id !== before.id || !p.controls || p.pipeline_revision !== before.pipeline_revision) return false;
  const epoch = p.control_epoch - before.control_epoch;
  if (change.kind === "start") return !epoch && p.status === "active" && p.revision === before.revision + 1;
  if (!sameDefinition(p, before)) return false;
  if (stopping(change)) return epoch === 1 && p.stop_mode === change.kind && p.control !== "running";
  if (change.kind === "resume") return epoch === 1 && p.control === "running";
  if (epoch) return false;
  if ("task" in change) {
    const task = p.controls.tasks.find((t) => t.id === change.task.id);
    return change.kind === "cancel" ? task?.status === "cancelled" : task?.status === "running" && !task.run_state && !task.retryable && p.control === "stopped" && p.controls.can_resume;
  }
  if (!("fields" in change) || !p.controls.tasks.some((t) => t.id === change.id)) return false;
  const item = await getProjectItem(p.id, change.id);
  return item.project_id === p.id && item.id === change.id && item.revision > (change.revision ?? 0) &&
    Object.entries(change.fields).every(([key, value]) => JSON.stringify(item[key as keyof typeof item]) === JSON.stringify(value));
}

function refusal(error: ApiRequestError) {
  const ctx = (error.body as { context?: { path?: string[]; dependency?: string | { item_id: string } } })?.context;
  return [error.message, ctx?.path?.join(" → "), typeof ctx?.dependency === "string" ? ctx.dependency : ctx?.dependency?.item_id].filter(Boolean).join(" · ");
}

export default function ProjectControls({ project, tr, connected, stale, observed }: {
  project: Project; tr: Tr; connected: boolean; stale: boolean; observed: number;
}) {
  const client = useQueryClient();
  const online = useSyncExternalStore(subscribe, () => onlineManager.isOnline());
  const [selection, select] = useState("");
  const [message, show] = useState("");
  const [connecting, connect] = useState<Attempt>();
  const facts = project.controls!;
  const [open, setOpen] = useState(project.status !== "active" || project.control !== "running" || facts.unknown > 0);
  const { id } = project;
  const task = facts.tasks.find((t) => t.id === selection);
  const locked = !connected || !online || stale;
  const refresh = async (saved?: Project) => {
    await client.cancelQueries({ queryKey: projectKey(id) });
    if (saved?.id === id) {
      client.setQueryData<Project>(projectKey(id), (known) => known && olderProject(saved, known) ? known : saved);
    }
    await Promise.all([
      refreshProject(client, id), client.invalidateQueries({ queryKey: boardKey(id) }),
      client.invalidateQueries({ queryKey: itemKey(id, selection) }),
    ]);
    const read = client.getQueryState<Project>(projectKey(id));
    return read?.status === "success" ? read.data : undefined;
  };
  const write = useMutation({
    retry: false, networkMode: "always",
    mutationFn: async ({ before, change }: Attempt) => {
      const result = await changeProject(before, change);
      return "project" in result ? result.project : undefined;
    },
    onSettled: async (saved, error, attempt) => {
      const why = refusalReason(error);
      if (why === "user_session_required" || why === "actor_required") return connect(attempt);
      const current = await refresh(saved);
      if (error instanceof ApiRequestError && error.status < 500 && error.status !== 408) return show(refusal(error));
      if (error && (!current || !await reflected(attempt, current).catch(() => false))) {
        return show(tr("응답을 받지 못해 적용 여부를 확인할 수 없어요. 최신 상태를 확인하세요.", "Response lost. Check the latest state before acting again."));
      }
      if ("fields" in attempt.change) select("");
      show(error ? tr("응답 유실 후 적용을 확인했어요.", "Change confirmed after a lost response.") : tr("요청을 반영했어요.", "Request accepted."));
    },
  });
  const busy = write.isPending || !!connecting;
  const run = (change: ProjectChange) => {
    if (busy || !online || (locked && !stopping(change))) return;
    show("");
    write.mutate({ before: project, change });
  };
  const props = { project, tr, locked, busy, run };
  const copy = async () => {
    const link = new URL(projectPath(id, task?.id), location.origin);
    const label = (task ? itemState(task, tr) : projectState(project, tr)).text;
    try {
      await navigator.clipboard.writeText([link.href, new Date(observed).toISOString(), "r" + (task ?? project).revision, "#" + facts.event_seq, label].join(" · "));
      show(tr("상태를 복사했어요.", "Status copied."));
    } catch { show(tr("복사할 수 없어요.", "Could not copy.")); }
  };
  return <>
    <AgentDetailSection title={tr("프로젝트 제어", "Project controls")} fold={{ foldable: true, open, keepMounted: true, onToggle: () => setOpen(!open) }}>
      <div className="grid min-w-0 grid-cols-1 gap-2 text-[13px] [overflow-wrap:anywhere]">
        <div className="flex flex-wrap items-center gap-2">
          <select className={inputClass + " w-full sm:w-72"} aria-label={tr("일감 편집", "Edit item")} name="task" value={selection} disabled={busy} onChange={(e) => { select(e.target.value); show(""); }}>
            <option value="">{tr("일감 선택", "Select item")}</option>
            {selection === "+" && <option value="+">{tr("새 일감", "New item")}</option>}
            {facts.tasks.map((t) => <option key={t.id} value={t.id}>{[t.number && `#${t.number}`, plainLine(t.title), itemState(t, tr).text].filter(Boolean).join(" · ")}</option>)}
          </select>
          <Button size="sm" variant="secondary" disabled={locked || busy || !!facts.edit_denied} onClick={() => { select("+"); show(""); }}>{tr("일감 추가", "Add item")}</Button>
          {project.status === "planned" && <Button size="sm" disabled={locked || busy || !facts.can_start} onClick={() => run({ kind: "start" })}>{tr("프로젝트 시작", "Start project")}</Button>}
          {facts.stop_modes.map((kind) => <Button key={kind} size="sm" variant={kind === "finish" ? "secondary" : "destructive"} disabled={busy || !online} onClick={() => run({ kind })}>
            {kind === "finish" ? tr("현재 단계 마무리", "Finish current stage") : tr("즉시 중단", "Stop now")}
          </Button>)}
          {project.control !== "running" && <Button size="sm" disabled={locked || busy || !facts.can_resume} onClick={() => run({ kind: "resume" })}>{tr("재개", "Resume")}</Button>}
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => void refresh()}>{tr("새로고침", "Refresh")}</Button>
          <Button size="sm" variant="ghost" onClick={copy}>{tr("상태 복사", "Copy status")}</Button>
        </div>
        <div className="text-[var(--fg-muted)]">
          {tr("마지막 확인", "Last checked")} {seoulTime(observed)}
          {facts.unknown > 0 ? <> · {tr(`상태를 확인하지 못한 실행이 ${facts.unknown}개 있어요`, `${facts.unknown} runs could not be checked`)}</> : null}
        </div>
        {(!connected || !online) && <span role="alert">{tr("연결이 끊겼어요. 다시 연결한 뒤 변경할 수 있어요.", "Disconnected. Reconnect to make changes.")}</span>}
        {connected && online && stale && <span>{tr("최신 상태를 확인하기 전까지 변경을 잠갔어요.", "Changes are locked until the latest state is confirmed.")}</span>}
        {facts.edit_denied && <span>{tr("세션과 실행이 모두 끝난 뒤 편집하고 재개할 수 있어요.", "Editing and resuming require all sessions and runs to settle.")}</span>}
        {selection === "+" ? <ProjectItemForm {...props} /> : task && <ExistingItem key={task.id} {...props} task={task} />}
        {connecting && <ConnectDeviceDialog tr={tr} followUp={tr("변경 전 상태를 다시 확인해요.", "The project will be checked again.")} onClose={() => connect(undefined)} onConnected={async () => {
          const latest = await refresh();
          connect(undefined);
          if (latest && !locked && sameDefinition(latest, connecting.before) && latest.control_epoch === connecting.before.control_epoch) write.mutate(connecting);
          else show(tr("상태가 바뀌어 다시 보내지 않았어요.", "State changed. Request was not repeated."));
        }} />}
      </div>
    </AgentDetailSection>
    {message && <span role="status" className="text-[13px] [overflow-wrap:anywhere]">{message}</span>}
  </>;
}
