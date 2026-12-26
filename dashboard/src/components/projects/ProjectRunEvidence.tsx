import { useQuery } from "@tanstack/react-query";
import { ChevronDown, ChevronRight, ExternalLink } from "lucide-react";
import { useState, type ReactNode } from "react";
import { getDiscordChannelInfo } from "../../api/agentActivity";
import type { JsonValue, ProjectItemStage, ProjectRun } from "../../api/generated/dashboardResponses";
import { request } from "../../api/httpClient";
import { getPipelineRevision, type ProjectItemDetail } from "../../api/projects";
import { redactSecrets } from "../../lib/agentObservability";
import { buildDiscordChannelLinks, isDiscordSnowflake } from "../agent-manager/discord-routing";
import { pipelineKey } from "./projectQueries";
import type { Tr } from "./projectView";

type Props = { item: ProjectItemDetail; stage: ProjectItemStage; tr: Tr };
const record = (v?: JsonValue): Record<string, JsonValue> => v && typeof v === "object" && !Array.isArray(v) ? v : {};
const publicText = (v?: JsonValue) => typeof v === "string" ? redactSecrets(v.trim()) : "";
const sha = (v?: JsonValue) => publicText(v).match(/^(?:[a-f0-9]{40}|sha256:[a-f0-9]{64})$/i)?.[0] ?? "";
const readOnly = { retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false } as const;
const event = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ (dispatch|refused|exit|inspect|cancelled) turn=[1-9]\d{0,8}( code=-?\d{1,3})?$/;

function Thread({ id, tr }: { id: string; tr: Tr }) {
  const { data } = useQuery({ queryKey: ["discord-channel", id], queryFn: () => getDiscordChannelInfo(id), ...readOnly });
  const { webUrl } = buildDiscordChannelLinks(id, data?.id === id ? data.guild_id : null);
  return webUrl ? (
    <a className="inline-flex items-center gap-1 text-[var(--accent-fg)] hover:underline" href={webUrl} target="_blank" rel="noopener noreferrer">
      {tr("스레드 열기", "Open thread")} <ExternalLink size={13} aria-hidden />
    </a>
  ) : <span>{tr("스레드", "Thread")} · {id} · {tr("링크 확인 불가", "Link unavailable")}</span>;
}

function Role({ item, run, missing }: { item: ProjectItemDetail; run: ProjectRun; missing: string }) {
  const { project_id: project, pinned_pipeline_revision: revision } = item;
  const { data } = useQuery({
    queryKey: [...pipelineKey(project), "revisions", revision],
    queryFn: ({ signal }) => getPipelineRevision(project, revision!, signal),
    enabled: revision != null && run.executor.type === "agent" && run.kind === "work",
    staleTime: Infinity, ...readOnly,
  });
  if (run.executor.type === "tool") return run.executor.tool;
  if (run.executor.type === "decision") return "decision";
  if (run.kind === "triage") return "triage";
  const stages = data && data.id === run.pipeline_revision_id && record(data.definition).stages;
  const stage = Array.isArray(stages) && stages.find((s) => record(s).id === run.stage_id);
  return publicText(record(record(stage).run).agent) || missing;
}

function receipt(name: string, data: JsonValue) {
  if (name === "rollout") return sha(record(data).deployed);
  const number = name === "pr" && publicText(record(data).url).match(/^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/pull\/(\d+)$/)?.[1];
  return number && `PR #${number}`;
}

function checks(report: JsonValue) {
  const { criteria, measures } = record(report);
  const findings = Array.isArray(criteria) ? criteria.map((mark) => {
    const { id, pass, reason } = record(mark);
    return [publicText(id), pass === true ? "✓" : "✗", publicText(reason)].filter(Boolean).join(" ");
  }) : [];
  const metrics = Object.entries(record(measures)).flatMap(([name, value]) =>
    typeof value === "number" || typeof value === "boolean" ? [`${publicText(name)} = ${value}`] : []);
  return [...findings, ...metrics];
}

function Results({ item, stage, tr }: Props) {
  const missing = tr("확인 불가", "Unavailable");
  const query = useQuery({
    queryKey: ["project-run", item.uid, stage.id, stage.key, stage.run_id, stage.attempt, stage.state],
    queryFn: async ({ signal }) => {
      const path = `/api/project-runs/${encodeURIComponent(stage.run_id!)}`;
      const { run, work } = await request(path, { signal, suppressErrorToast: true }, "ProjectRunDetailResponse");
      if (run.id !== stage.run_id || run.item_uid !== item.uid || run.stage_id !== stage.id ||
          run.instance_key !== stage.key || record(record(work).stage).round !== stage.attempt) return null;
      const inputs = record(record(work).inputs);
      const refs = run.input.refs.filter((ref) => ["commit", "main_commit", "rollout", "pr"].includes(ref.output)).map((ref) => {
        const source = record(inputs[ref.stage]);
        const artifact = record(source[ref.output] ?? record(source[ref.key])[ref.output]);
        const value = artifact.hash === ref.hash && receipt(ref.output, artifact.value);
        return [ref.stage, ref.output, sha(ref.hash), value].filter(Boolean).join(" · ");
      });
      return { run, refs };
    },
    ...readOnly, gcTime: 0,
  });
  if (!query.data) return <span role="status">{query.isPending ? tr("결과를 불러오는 중", "Loading results") : missing}</span>;
  const { run, refs } = query.data;
  const { executor, verdict } = run;
  const handle = record(run.handle);
  const lane = executor.type === "agent" && executor.lane && handle.run_id === run.id && handle.provider === executor.provider;
  const host = lane && (handle.host === "mac" || handle.host === "wsl") ? handle.host : null;
  const log = host && Array.isArray(handle.log) ? handle.log.slice(-24).filter((line) => typeof line === "string" && event.test(line)) : [];
  const evidence = record(run.evidence);
  const report = record(verdict?.report);
  const reasons = [verdict?.comment, report.reason, evidence.error, evidence.exception,
    ...(run.failures ?? []).flatMap((failure) => [failure.class, ...failure.reasons, ...failure.tests])].map(publicText);
  const results = [...checks(report), ...Object.entries(record(report.candidates)).flatMap(([name, value]) =>
    checks(value).map((line) => `${publicText(name)} · ${line}`))];
  const outputs = run.outputs?.flatMap((draft) => Object.entries(draft.outputs).map(([name, artifact]) => {
    const hash = sha(artifact.hash);
    const label = [draft.name, name, artifact.kind, hash, receipt(name, artifact.value)].filter(Boolean).join(" · ");
    return <div key={JSON.stringify([draft.name, name])}>{artifact.kind === "file" && hash.startsWith("sha256:")
      ? <a className="text-[var(--accent-fg)] underline" href={`/api/project-artifacts/${hash}`} download>{label}</a> : label}</div>;
  }));
  const row = (label: string, value: ReactNode) => (
    <div className="grid min-w-0 grid-cols-[6rem_1fr] gap-2">
      <dt className="text-[var(--fg-muted)]">{label}</dt><dd className="m-0 min-w-0 whitespace-pre-wrap">{value || missing}</dd>
    </div>
  );
  return (
    <dl className="m-0 grid min-w-0 gap-2">
      {row(tr("결과", "Result"), [run.outcome ?? run.state, verdict?.choice, run.picked].filter(Boolean).join(" · "))}
      {row(tr("역할", "Role"), <Role item={item} run={run} missing={missing} />)}
      {row(tr("실행 주체", "Executor"), executor.type === "agent" ? [executor.provider, executor.agent ?? executor.lane].filter(Boolean).join(" · ") : executor.type)}
      {row(tr("컴퓨터", "Computer"), host)}
      {row(tr("쓴 모델", "Model used"), publicText(evidence.model) || (lane &&
        tr("보내온 값이 없어요", "Nothing was reported")))}
      {stage.attempt > 1 && row(tr("회차 / 시도", "Round / attempt"), `${stage.attempt} / ${run.attempt}`)}
      {row(tr("판정 이유", "Reasons"), [...new Set(reasons.filter(Boolean))].join("\n"))}
      {row(tr("산출물", "Outputs"), outputs?.length ? outputs : null)}
      {row(tr("검증", "Checks"), results.join("\n"))}
      {refs.length > 0 && row(tr("참조 산출물", "References"), refs.join("\n"))}
      {row(tr("실행 로그", "Run log"), log.length ? <code>{log.join("\n")}</code> : null)}
    </dl>
  );
}

export function ProjectRunEvidence({ item, stage, tr, children }: Props & { children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const retries = stage.retry_reasons ?? [];
  const thread = typeof stage.thread === "string" && isDiscordSnowflake(stage.thread) ? stage.thread : null;
  const row = "flex w-full min-w-0 items-center gap-2";
  const Icon = open ? ChevronDown : ChevronRight;
  return (
    <li className="min-w-0 text-[13px] leading-6">
      {stage.run_id || thread || retries.length > 0 ? (
        <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className={`${row} min-h-9 border-0 bg-transparent p-0 text-left text-inherit hover:text-[var(--accent-fg)]`}>
          {children}<Icon size={14} aria-hidden />
        </button>
      ) : <div className={row}>{children}</div>}
      {open && (
        <div className="grid min-w-0 gap-3 rounded-[var(--r-sm)] bg-[var(--bg-2)] p-3 leading-5">
          {retries.length > 0 && (
            <div className="min-w-0">
              <div className="font-medium">{tr("다시 한 이유", "Why it ran again")}</div>
              <ol className="m-0 grid list-none gap-1 p-0 text-[var(--fg-dim)]">
                {retries.map((reason, i) => (
                  <li key={i}>{tr(`${i + 1}회차`, `Round ${i + 1}`)} · {publicText(reason)}</li>
                ))}
              </ol>
            </div>
          )}
          {thread && <Thread id={thread} tr={tr} />}
          {stage.run_id && <Results item={item} stage={stage} tr={tr} />}
        </div>
      )}
    </li>
  );
}
