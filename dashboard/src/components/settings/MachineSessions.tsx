import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { getNodeSessionOutput, nodeControlUnavailable, stopNodeSession, type ClusterNode, type NodeSession } from "../../api/clusterNodes";
import { Cap } from "../common/KitPrimitives";
import type { SettingsTr } from "./SettingsPanelTypes";
import { DetailSection, SettingsAction, SettingsNotice } from "./SettingsPrimitives";

export const NODE_SESSIONS_QUERY_KEY = ["cluster-node-sessions"];
const OUTPUT_REFRESH_MS = 5_000;
const VISIBLE_SESSIONS = 20;

function blockedReason(reason: string, tr: SettingsTr): string {
  if (reason === "stale") return tr("컴퓨터 상태를 새로 받은 뒤 조작할 수 있어요.", "Controls require a fresh node snapshot.");
  if (reason === "offline") return tr("꺼진 컴퓨터라 조작할 수 없어요.", "Node is offline.");
  if (reason === "unreachable") return tr("컴퓨터 연결을 확인한 뒤 조작할 수 있어요.", "Forwarding authentication and target identity must be verified.");
  return tr("작업을 보낼 주소를 먼저 정해 주세요.", "Configure a trusted forwarding origin first.");
}

function SessionOutput({ id, tr }: { id: NodeSession["id"]; tr: SettingsTr }) {
  const output = useQuery({
    queryKey: ["cluster-session-output", id],
    queryFn: ({ signal }) => getNodeSessionOutput(id, signal),
    refetchInterval: OUTPUT_REFRESH_MS,
    retry: false,
  });
  return (
    <div aria-label={tr("세션 출력", "Session output")} role="region" className="min-w-0 pt-2">
      {output.isError ? <SettingsNotice role="alert" tone="err">{output.error.message}</SettingsNotice> : null}
      {output.isFetching && !output.data ? <Cap>{tr("출력을 불러오는 중…", "Loading output…")}</Cap> : null}
      {output.data ? (
        <>
          <Cap className="block">{output.data.backend} · {output.data.output_format} · {new Date(output.data.captured_at_ms).toLocaleTimeString()}</Cap>
          {!output.data.available ? <Cap className="block">{output.data.unavailable_reason || tr("출력에 연결할 수 없어요.", "Output is unavailable.")}</Cap> : null}
          <pre className="m-0 mt-1.5 max-h-80 overflow-auto rounded-[var(--r-sm)] border border-[var(--line-soft)] p-3 font-mono text-xs leading-5 whitespace-pre-wrap [overflow-wrap:anywhere]">{output.data.recent_output}</pre>
        </>
      ) : null}
    </div>
  );
}

export function MachineSessions({ node, sessions, failed, localId, stale, tr }: {
  node: ClusterNode; sessions: NodeSession[]; failed: boolean; localId?: string | null; stale: boolean; tr: SettingsTr;
}) {
  const queryClient = useQueryClient();
  const [selected, setSelected] = useState<NodeSession["id"] | null>(null);
  const [confirming, setConfirming] = useState<string | null>(null);
  const stop = useMutation({
    mutationFn: stopNodeSession,
    onSuccess: () => {
      setConfirming(null);
      void queryClient.invalidateQueries({ queryKey: NODE_SESSIONS_QUERY_KEY });
    },
  });
  const controlReason = nodeControlUnavailable(node, localId, stale);
  const blocked = Boolean(controlReason) || failed;
  if (sessions.length === 0 && !failed) return null;

  return (
    <DetailSection title={tr("세션", "Sessions")}>
      {failed ? <SettingsNotice role="alert" tone="err">{tr("세션 목록을 새로 받지 못했어요.", "Session ownership refresh failed.")}</SettingsNotice> : null}
      {controlReason && sessions.length > 0 ? <Cap className="block py-1">{blockedReason(controlReason, tr)}</Cap> : null}
      {sessions.slice(0, VISIBLE_SESSIONS).map((session) => {
        const key = session.session_key;
        return (
          <div key={session.id} className="border-b border-[var(--line-soft)] py-2 last:border-b-0">
            <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5">
              <span className="min-w-[10rem] flex-1 text-[13px] leading-5 [overflow-wrap:anywhere]">
                {session.name || key || session.id}
                <Cap className="ml-2">{[session.provider, session.status].filter(Boolean).join(" · ")}</Cap>
              </span>
              {key && confirming === key ? (
                <span className="flex flex-wrap items-center gap-2">
                  <Cap>{tr("이 세션을 멈출까요?", "Stop this session?")}</Cap>
                  <SettingsAction variant="destructive" disabled={blocked || stop.isPending} onClick={() => stop.mutate(key)}>{tr("멈추기", "Confirm stop")}</SettingsAction>
                  <SettingsAction variant="ghost" onClick={() => setConfirming(null)}>{tr("취소", "Cancel")}</SettingsAction>
                </span>
              ) : (
                <span className="flex flex-wrap gap-2">
                  <SettingsAction variant="ghost" disabled={blocked && selected !== session.id} onClick={() => setSelected((current) => (current === session.id ? null : session.id))}>
                    {selected === session.id ? tr("출력 닫기", "Close output") : tr("출력 보기", "View output")}
                  </SettingsAction>
                  <SettingsAction variant="ghost" disabled={blocked || stop.isPending || !key} onClick={() => setConfirming(key ?? null)}>{tr("실행 중지", "Stop")}</SettingsAction>
                </span>
              )}
            </div>
            {selected === session.id && !blocked ? <SessionOutput id={session.id} tr={tr} /> : null}
          </div>
        );
      })}
      {stop.isError ? <SettingsNotice role="alert" tone="err" className="mt-2">{stop.error.message}</SettingsNotice> : null}
    </DetailSection>
  );
}
