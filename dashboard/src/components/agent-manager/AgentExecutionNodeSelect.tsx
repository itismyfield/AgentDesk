import { useEffect, useId, useRef, useState } from "react";
import { getAgentExecutionNode, setAgentExecutionNode } from "../../api/agentExecutionNode";
import { getClusterNodes, type ClusterNode } from "../../api/clusterNodes";
import { Button } from "../../kit/free/button-clean";
import { Select } from "../../kit/free/select-clean";
import { StatusDot } from "../common/KitPrimitives";
import type { Translator } from "./types";
import { nodePlatformLabel, nodeRoleLabel } from "../../lib/nodeLabels";

export function AgentExecutionNodeSelect({ agentId, provider, tr, onSaved }: {
  agentId: string; provider: string; tr: Translator; onSaved?: () => void;
}) {
  const id = useId();
  const saveGeneration = useRef(0);
  const [nodes, setNodes] = useState<ClusterNode[]>([]);
  const [selected, setSelected] = useState("");
  const [saved, setSaved] = useState("");
  const [enforced, setEnforced] = useState(false);
  const [loading, setLoading] = useState(true);
  const [ready, setReady] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [success, setSuccess] = useState(false);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    ++saveGeneration.current;
    setSaving(false);
    setLoading(true);
    setReady(false);
    setError(null);
    setSuccess(false);
    void Promise.all([getAgentExecutionNode(agentId, controller.signal), getClusterNodes(controller.signal)])
      .then(([policy, cluster]) => {
        if (controller.signal.aborted) return;
        setSelected(policy.default_node_id ?? "");
        setSaved(policy.default_node_id ?? "");
        setEnforced(policy.routing_enforced);
        setNodes(cluster.nodes);
        setReady(true);
      }).catch((failure: unknown) => {
        if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : String(failure));
      }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => { controller.abort(); ++saveGeneration.current; };
  }, [agentId, reload]);

  const save = async () => {
    const generation = ++saveGeneration.current;
    setSaving(true);
    setError(null);
    setSuccess(false);
    try {
      const policy = await setAgentExecutionNode(agentId, selected || null);
      if (generation !== saveGeneration.current) return;
      setSaved(policy.default_node_id ?? "");
      setSelected(policy.default_node_id ?? "");
      setSuccess(true);
      onSaved?.();
    } catch (failure) {
      if (generation !== saveGeneration.current) return;
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally { if (generation === saveGeneration.current) setSaving(false); }
  };
  const node = nodes.find((entry) => entry.instance_id === selected);
  const readiness = node?.execution_readiness?.providers[provider];
  const unavailable = selected !== "" && (!node || node.status !== "online" || !readiness?.eligible);
  const labelText = tr("먼저 실행할 컴퓨터", "Preferred execution device");
  const options = [
    { value: "", label: tr("기본 정책 사용", "Use default policy") },
    ...(selected && !node ? [{ value: selected, label: `${selected} — ${tr("등록 정보 없음", "Not registered")}` }] : []),
    ...nodes.map((entry) => ({
      value: entry.instance_id,
      disabled: !enforced,
      label: `${entry.hostname || entry.instance_id} · ${nodeRoleLabel(entry.effective_role, tr)} · ${nodePlatformLabel(entry.capabilities.execution_readiness?.os, tr)}${entry.status !== "online" ? ` · ${tr("오프라인", "Offline")}` : ""}`,
    })),
  ];

  return (
    <div className="flex min-w-0 flex-col gap-2 md:col-span-2">
      <span className="text-[13px] leading-5 font-medium text-[var(--fg)]">{labelText}</span>
      <div>
          <div className="flex flex-wrap items-center gap-2">
            <div className="min-w-0 flex-[1_1_12rem]">
              <Select
                id={id}
                name="execution_node"
                aria-label={labelText}
                value={selected}
                disabled={!ready || loading || saving}
                options={options}
                onChange={(value) => { setSelected(value); setSuccess(false); }}
              />
            </div>
            <Button
              variant="primary"
              className="pointer-coarse:min-h-11!"
              disabled={!ready || loading || saving || selected === saved || (!enforced && selected !== "")}
              onClick={() => void save()}
            >
              {saving ? tr("저장 중…", "Saving…") : tr("저장", "Save")}
            </Button>
            <Button
              variant="ghost"
              className="pointer-coarse:min-h-11!"
              disabled={loading || saving}
              onClick={() => setReload((value) => value + 1)}
            >
              {tr("새로고침", "Refresh")}
            </Button>
          </div>
          <p className="m-0 mt-2 text-xs leading-5 text-[var(--fg-muted)]">
            {tr("새 대화와 스레드부터 이 컴퓨터에서 시작하고, 진행 중인 대화는 옮기지 않아요. 컴퓨터가 준비될 때까지 메시지는 기다려요. /node로 고른 컴퓨터가 우선이에요.",
              "New conversations and threads start on this computer; existing ones stay where they are. Messages wait until it is ready. A /node selection takes priority.")}
            {node?.capabilities.execution_readiness?.os === "windows" ? ` ${tr("Windows에서는 공식 통신 방식을 골라 주세요.", "For Windows, choose official mode.")}` : null}
          </p>
        </div>
        {!loading && !enforced && !error && (
          <div role="status" className="flex min-w-0 items-start gap-2.5 text-xs leading-5 text-[var(--fg-dim)]">
            <StatusDot tone="warn" className="mt-1.5" />
            <span className="min-w-0 flex-1">
              {tr("지금 서버는 컴퓨터를 골라 보내지 않아요. 운영 설정에서 켜면 고를 수 있어요.", "Node placement is not enforced on this server. Enable placement before selecting a device.")}
            </span>
          </div>
        )}
        {!loading && unavailable && (
          <div role="status" className="flex min-w-0 items-start gap-2.5 text-xs leading-5 text-[var(--fg-dim)]">
            <StatusDot tone="warn" className="mt-1.5" />
            <span className="min-w-0 flex-1">
              {tr("고른 컴퓨터가 준비됐는지 확인할 수 없어요. 연결, AI 서비스 로그인, 작업 경로를 확인해 주세요.", "The selected device is not ready. Check its connection, provider sign-in, and workspace.")}
            </span>
          </div>
        )}
        {error && (
          <div role="alert" className="flex min-w-0 items-start gap-2.5 rounded-[var(--r-sm)] bg-[var(--err-soft)] px-3 py-2 text-xs leading-5 text-[var(--fg)]">
            <StatusDot tone="err" className="mt-1.5" />
            <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{error}</span>
          </div>
        )}
        {success && <p role="status" className="m-0 text-xs text-[var(--ok)]">{tr("저장했어요. 새 세션부터 적용돼요.", "Saved. Applies to new sessions.")}</p>}
    </div>
  );
}
