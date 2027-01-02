import { useMutation, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { refusalReason } from "../../api/decisions";
import { ApiRequestError } from "../../api/httpClient";
import { changeProject, type Project, type ProjectChange } from "../../api/projects";
import { ConnectDeviceDialog } from "../decisions/ConnectDeviceDialog";
import { boardKey, itemKey, itemOptions, olderProject, projectKey, refreshProject, waitingKey } from "./projectQueries";
import type { Tr } from "./projectView";

type Attempt = { before: Project; change: ProjectChange };

const stopping = ({ kind }: ProjectChange) => kind === "immediate" || kind === "finish";

function sameDefinition(p: Project, before: Project) {
  return p.id === before.id && p.pipeline_revision === before.pipeline_revision && p.revision === before.revision;
}

async function reflected(client: QueryClient, { before, change }: Attempt, p: Project) {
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
  const item = await client.fetchQuery({ ...itemOptions(p.id, change.id), staleTime: 0 });
  return item.revision > (change.revision ?? 0) &&
    Object.entries(change.fields).every(([key, value]) => JSON.stringify(item[key as keyof typeof item]) === JSON.stringify(value));
}

function refusal(error: ApiRequestError) {
  const ctx = (error.body as { context?: { path?: string[]; dependency?: string | { item_id: string } } })?.context;
  return [error.message, ctx?.path?.join(" → "), typeof ctx?.dependency === "string" ? ctx.dependency : ctx?.dependency?.item_id].filter(Boolean).join(" · ");
}

function acceptedMessage(change: ProjectChange, tr: Tr) {
  if (change.kind === "cancel") return tr("일감을 취소했어요. 끝남으로 옮겼어요.", "Item cancelled and moved to Done.");
  if (change.kind === "reopen") return tr("재시도 준비를 마쳤어요. 프로젝트 제어에서 재개를 누르면 다시 시작해요.", "Retry prepared. Resume from Project controls to start again.");
  return tr("요청을 반영했어요.", "Request accepted.");
}

export function useProjectChange({
  project,
  itemId,
  online,
  locked,
  tr,
  onAccepted,
}: {
  project: Project;
  itemId?: string;
  online: boolean;
  locked: boolean;
  tr: Tr;
  onAccepted?: (change: ProjectChange) => void;
}) {
  const client = useQueryClient();
  const [message, show] = useState("");
  const [connecting, connect] = useState<Attempt>();
  const { id } = project;

  const refresh = async (saved?: Project) => {
    await client.cancelQueries({ queryKey: projectKey(id) });
    if (saved?.id === id) {
      client.setQueryData<Project>(projectKey(id), (known) => known && olderProject(saved, known) ? known : saved);
    }
    await Promise.all([
      refreshProject(client, id),
      client.invalidateQueries({ queryKey: boardKey(id) }),
      client.invalidateQueries({ queryKey: waitingKey(id) }),
      ...(itemId ? [client.invalidateQueries({ queryKey: itemKey(id, itemId) })] : []),
    ]);
    const read = client.getQueryState<Project>(projectKey(id));
    return read?.status === "success" ? read.data : undefined;
  };

  const write = useMutation({
    retry: false,
    networkMode: "always",
    mutationFn: async ({ before, change }: Attempt) => {
      const result = await changeProject(before, change);
      return "project" in result ? result.project : undefined;
    },
    onSettled: async (saved, error, attempt) => {
      const why = refusalReason(error);
      if (why === "user_session_required" || why === "actor_required") return connect(attempt);
      const current = await refresh(saved);
      if (error instanceof ApiRequestError && error.status < 500 && error.status !== 408) return show(refusal(error));
      if (error && (!current || !await reflected(client, attempt, current).catch(() => false))) {
        return show(tr("응답을 받지 못해 적용 여부를 확인할 수 없어요. 최신 상태를 확인하세요.", "Response lost. Check the latest state before acting again."));
      }
      onAccepted?.(attempt.change);
      show(error ? tr("서버 응답은 놓쳤지만 변경은 적용됐어요.", "The response was lost, but the change was applied.") : acceptedMessage(attempt.change, tr));
    },
  });

  const busy = write.isPending || !!connecting;
  const run = (change: ProjectChange) => {
    if (busy || !online || (locked && !stopping(change))) return;
    show("");
    write.mutate({ before: project, change });
  };

  const dialog = connecting ? (
    <ConnectDeviceDialog
      tr={tr}
      followUp={tr("변경 전 상태를 다시 확인해요.", "The project will be checked again.")}
      onClose={() => connect(undefined)}
      onConnected={async () => {
        const latest = await refresh();
        connect(undefined);
        if (latest && !locked && sameDefinition(latest, connecting.before) && latest.control_epoch === connecting.before.control_epoch) {
          write.mutate(connecting);
        } else {
          show(tr("상태가 바뀌어 다시 보내지 않았어요.", "State changed. Request was not repeated."));
        }
      }}
    />
  ) : null;

  return { run, busy, message, show, refresh, dialog };
}
