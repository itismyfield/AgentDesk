import { useMutation, useQueryClient } from "@tanstack/react-query";
import { RotateCcw } from "lucide-react";
import { useState } from "react";
import type { ClusterNode, ClusterNodesResponse } from "../../api/clusterNodes";
import { ApiRequestError } from "../../api/httpClient";
import { saveWorktreeDir, type Workspace } from "../../api/projects";
import { Cap } from "../common/KitPrimitives";
import { machineRole } from "../settings/SettingsMachineModel";
import { SettingsAction, SettingsNotice, SettingsSectionHead, SettingsTextField } from "../settings/SettingsPrimitives";
import { useMachineNodes } from "../settings/useMachineNodes";
import { WORKSPACES_KEY } from "./projectQueries";
import type { Tr } from "./projectView";

const lastingName = (node: ClusterNode) =>
  node.hostname && node.instance_id === `${node.hostname}-${node.process_id}` ? node.hostname : node.instance_id;

function hubName(machines: ClusterNodesResponse | undefined) {
  const local = machines?.cluster.local_instance_id;
  const hub = machines?.nodes.find((node) => node.status === "online" && machineRole(node.effective_role) === "Hub")
    ?? machines?.nodes.find((node) => node.instance_id === local);
  return hub ? lastingName(hub) : local;
}

function FolderRow({ workspace, node, name, saved, tr }: { workspace: string; node: string; name: string; saved: string; tr: Tr }) {
  const client = useQueryClient();
  const [draft, setDraft] = useState<string | null>(null);
  const value = draft ?? saved;
  const save = useMutation({
    networkMode: "always",
    mutationFn: (dir: string | null) => saveWorktreeDir(workspace, node, dir),
    onSuccess: async ({ worktree_dirs }) => {
      await client.cancelQueries({ queryKey: WORKSPACES_KEY });
      client.setQueryData<Workspace[]>(WORKSPACES_KEY, (known) => known?.map((entry) => (entry.id === workspace ? { ...entry, worktree_dirs } : entry)));
      setDraft(null);
    },
    onSettled: () => void client.invalidateQueries({ queryKey: WORKSPACES_KEY }),
  });
  const refused = save.error instanceof ApiRequestError && save.error.body !== undefined ? save.error.message
    : save.isError ? tr("저장됐는지 확인하지 못했어요. 연결을 확인하고 다시 해 주세요.", "Could not confirm the save. Check the connection and try again.") : undefined;
  const label = tr(`${name} 작업 폴더`, `Work folder on ${name}`);
  return (
    <li data-folder-node={node} className="grid min-w-0 gap-2 border-b border-[var(--line-soft)] py-3">
      <div className="min-w-0 [overflow-wrap:anywhere]">
        <div className="text-[13.5px] leading-5 font-medium text-[var(--fg)]">{name}</div>
        <Cap className="mt-0.5 block">{tr("지금 위치", "Current location")} · {saved
          ? <span className="font-mono">{saved}</span>
          : tr("기본 위치 (AgentDesk 데이터 폴더 안 worktrees)", "Default (worktrees in the AgentDesk data folder)")}</Cap>
      </div>
      <form
        className="flex min-w-0 flex-wrap items-start gap-2"
        onSubmit={(event) => {
          event.preventDefault();
          if (!save.isPending && value.trim() && value.trim() !== saved) save.mutate(value.trim());
        }}
      >
        <SettingsTextField
          aria-label={label}
          className="min-w-0 flex-[1_1_16rem]"
          inputClassName="font-mono"
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          placeholder={tr("폴더의 절대 경로", "Absolute path to a folder")}
          value={value}
          error={refused}
          disabled={save.isPending}
          onChange={(event) => {
            save.reset();
            setDraft(event.target.value);
          }}
        />
        <div className="flex flex-wrap gap-2">
          <SettingsAction type="submit" size="md" variant="primary" loading={save.isPending} disabled={save.isPending || !value.trim() || value.trim() === saved}>{tr("저장", "Save")}</SettingsAction>
          {saved ? <SettingsAction size="md" icon={<RotateCcw />} disabled={save.isPending} onClick={() => save.mutate(null)}>{tr("기본값으로 되돌리기", "Reset to default")}</SettingsAction> : null}
        </div>
      </form>
    </li>
  );
}

export function WorkspaceFolders({ workspace, tr }: { workspace: Workspace; tr: Tr }) {
  const machines = useMachineNodes();
  const hub = hubName(machines.data);
  const nodes = [...new Set([...(workspace.nodes.length ? workspace.nodes : hub ? [hub] : []), ...Object.keys(workspace.worktree_dirs)])];
  const nameOf = (id: string) => machines.data?.nodes.find((node) => node.instance_id === id || lastingName(node) === id)?.hostname || id;
  return (
    <section aria-label={tr("작업 폴더", "Work folders")} className="w-full max-w-[720px] min-w-0">
      <SettingsSectionHead level={2} title={tr("작업 폴더", "Work folders")} description={tr("컴퓨터마다 일감의 작업 폴더를 두는 곳이에요.", "Where each computer keeps the folders items work in.")} />
      <SettingsNotice className="mt-3">{tr("바꾼 위치는 새 일감부터 써요. 이미 시작한 일감은 쓰던 폴더에서 이어 가요.", "A new location applies to new items. Items already started stay in their folder.")}</SettingsNotice>
      <ul className="m-0 mt-1 list-none p-0">
        {nodes.map((node) => <FolderRow key={node} workspace={workspace.id} node={node} name={nameOf(node)} saved={workspace.worktree_dirs[node] ?? ""} tr={tr} />)}
      </ul>
      {!nodes.length && !machines.isPending ? <SettingsNotice tone="err" role="alert" className="mt-3">{tr("컴퓨터를 확인하지 못했어요.", "Could not check the computers.")}</SettingsNotice> : null}
    </section>
  );
}
