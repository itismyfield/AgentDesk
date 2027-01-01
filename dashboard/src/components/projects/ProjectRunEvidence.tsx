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
import { runOutcome, type Tr } from "./projectView";

type Props = { item: ProjectItemDetail; stage: ProjectItemStage; tr: Tr };
const record = (v?: JsonValue): Record<string, JsonValue> => v && typeof v === "object" && !Array.isArray(v) ? v : {};
const publicText = (v?: JsonValue) => typeof v === "string" ? redactSecrets(v.trim()) : "";
const sha = (v?: JsonValue) => publicText(v).match(/^(?:[a-f0-9]{40}|sha256:[a-f0-9]{64})$/i)?.[0] ?? "";
function cloudUrl(v?: JsonValue) {
  if (typeof v !== "string" || !v.startsWith("https://") || publicText(v) !== v) return null;
  try {
    const url = new URL(v);
    return url.protocol === "https:" && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}
const readOnly = { retry: false, refetchOnWindowFocus: false, refetchOnReconnect: false } as const;
const event = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ (dispatch|refused|exit|inspect|cancelled) turn=[1-9]\d{0,8}( code=-?\d{1,3})?$/;

export function stageThread(stage: ProjectItemStage) {
  return typeof stage.thread === "string" && isDiscordSnowflake(stage.thread) ? stage.thread : null;
}

export function Thread({ id, tr, name }: { id: string; tr: Tr; name?: string }) {
  const { data, isPending } = useQuery({ queryKey: ["discord-channel", id], queryFn: () => getDiscordChannelInfo(id), ...readOnly });
  if (isPending) return null;
  const { webUrl } = buildDiscordChannelLinks(id, data?.id === id ? data.guild_id : null);
  return webUrl ? (
    <a className="inline-flex min-w-0 items-center gap-1 text-[var(--accent-fg)] hover:underline pointer-coarse:min-h-11" href={webUrl} target="_blank" rel="noopener noreferrer">
      {name && `${name} · `}{tr("스레드 열기", "Open thread")} <ExternalLink size={13} aria-hidden />
    </a>
  ) : <span>{tr("스레드", "Thread")} · {id} · {tr("링크 확인 불가", "Link unavailable")}</span>;
}

function useRole(item: ProjectItemDetail, run: ProjectRun | undefined, tr: Tr) {
  const { project_id: project, pinned_pipeline_revision: revision } = item;
  const { data } = useQuery({
    queryKey: [...pipelineKey(project), "revisions", revision],
    queryFn: ({ signal }) => getPipelineRevision(project, revision!, signal),
    enabled: revision != null && run?.executor.type === "agent" && run.kind === "work",
    staleTime: Infinity, ...readOnly,
  });
  if (!run || run.executor.type === "tool") return "";
  if (run.executor.type === "decision") return tr("결정", "Decision");
  if (run.kind === "triage") return tr("분류", "Triage");
  const stages = data && data.id === run.pipeline_revision_id && record(data.definition).stages;
  const stage = Array.isArray(stages) && stages.find((s) => record(s).id === run.stage_id);
  const role = publicText(record(record(stage).run).agent);
  if (role === "reviewer") return tr("리뷰", "Review");
  if (role === "implementer") return tr("구현", "Implementation");
  if (role === "verifier") return tr("검증", "Verification");
  if (role === "triage") return tr("분류", "Triage");
  return role;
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
      const submit = record(record(work).submit);
      const draft = Array.isArray(submit.candidates) ? record(submit.candidates[0]) : submit;
      return {
        run, refs, name: publicText(record(record(work).stage).name),
        expectsOutputs: Object.keys(record(draft.outputs)).length > 0,
        expectsChecks: Array.isArray(submit.criteria) && submit.criteria.length > 0,
      };
    },
    ...readOnly, gcTime: 0,
  });
  const role = useRole(item, query.data?.run, tr);
  if (!query.data) return <span role="status">{query.isPending ? tr("결과를 불러오는 중", "Loading results") : missing}</span>;
  const { run, refs, name, expectsOutputs, expectsChecks } = query.data;
  const { executor, verdict } = run;
  const handle = record(run.handle);
  const cloud = executor.type === "agent" && run.node_id?.startsWith("cloud:") ? publicText(run.node_id.slice(6)) : "";
  const link = cloud ? cloudUrl(handle.url) : null;
  const lane = !cloud && executor.type === "agent" && executor.lane && handle.run_id === run.id && handle.provider === executor.provider;
  const host = lane && (handle.host === "mac" || handle.host === "wsl") ? handle.host : null;
  const log = host && Array.isArray(handle.log) ? handle.log.slice(-24).filter((line) => typeof line === "string" && event.test(line)) : [];
  const evidence = record(run.evidence);
  const computer = host ?? publicText(record(evidence.session).host).replace(/-release$/, "");
  const computers: Record<string, string> = {
    "mac-book": tr("맥북", "MacBook"), "mac-mini": tr("맥 미니", "Mac mini"), mac: tr("맥", "Mac"), wsl: "WSL", "win-wsl": "WSL",
  };
  const settled = run.state === "settled";
  const ran = settled && executor.type === "agent" && run.started_at != null;
  const choice = run.input.ask?.options.find((option) => (option.key ?? option.label) === verdict?.choice);
  const report = record(verdict?.report);
  const reasons = [verdict?.comment, report.reason, evidence.error, evidence.exception,
    ...(run.failures ?? []).flatMap((failure) => [...failure.reasons, ...failure.tests])].map(publicText);
  const results = [...checks(report), ...Object.entries(record(report.candidates)).flatMap(([name, value]) =>
    checks(value).map((line) => `${publicText(name)} · ${line}`))];
  const outputs = run.outputs?.flatMap((draft) => Object.entries(draft.outputs).map(([name, artifact]) => {
    const hash = sha(artifact.hash);
    const label = [draft.name, name, artifact.kind, hash, receipt(name, artifact.value)].filter(Boolean).join(" · ");
    return <div key={JSON.stringify([draft.name, name])}>{artifact.kind === "file" && hash.startsWith("sha256:")
      ? <a className="text-[var(--accent-fg)] underline" href={`/api/project-artifacts/${hash}`} download>{label}</a> : label}</div>;
  }));
  const row = (label: string, value: ReactNode, required = false) => value || required ? (
    <div className="grid min-w-0 grid-cols-[5rem_minmax(0,1fr)] gap-2">
      <dt className="text-[var(--fg-muted)]">{label}</dt><dd className="m-0 min-w-0 whitespace-pre-wrap">{value || missing}</dd>
    </div>
  ) : null;
  return (
    <dl className="m-0 grid min-w-0 gap-2">
      {settled && row(tr("결과", "Result"), [run.outcome && runOutcome(run.outcome, tr), choice?.label, run.picked].filter(Boolean).join(" · "), true)}
      {row(tr("역할", "Role"), executor.type === "tool" ? name || tr("자동 실행", "Automation") : role, settled)}
      {row(tr("실행 주체", "Executor"), executor.type === "agent" ? [executor.provider, executor.agent ?? executor.lane].filter(Boolean).join(" · ")
        : executor.type === "tool" ? tr("자동 도구", "Tool") : tr("사람", "Person"))}
      {row(tr("배정 이유", "Assignment reason"), publicText(evidence.assignment_reason))}
      {row(tr("고른 이유", "Pick reason"), publicText(evidence.pick_reason))}
      {row(tr("다시 부른 이유", "Why it was called again"), publicText(evidence.recalled))}
      {cloud ? row(tr("실행 위치", "Location"), `${tr("클라우드", "Cloud")} · ${cloud}`) :
        row(tr("컴퓨터", "Computer"), Object.hasOwn(computers, computer) ? computers[computer] : computer, ran)}
      {link && row(tr("세션", "Session"), <a className="inline-flex min-w-0 items-center gap-1 text-[var(--accent-fg)] hover:underline pointer-coarse:min-h-11" href={link} target="_blank" rel="noopener noreferrer">
        {tr("세션 열기", "Open session")} <ExternalLink size={13} aria-hidden />
      </a>)}
      {row(tr("쓴 모델", "Model used"), publicText(evidence.model), ran)}
      {stage.attempt > 1 && row(tr("회차 / 시도", "Round / attempt"), `${stage.attempt} / ${run.attempt}`)}
      {row(tr("판정 이유", "Reasons"), [...new Set(reasons.filter(Boolean))].join("\n"), settled && (run.outcome === "failed" || run.outcome === "errored"))}
      {row(tr("산출물", "Outputs"), outputs?.length ? outputs : null, expectsOutputs && (run.outcome === "passed" || run.outcome === "rejected"))}
      {row(tr("검증", "Checks"), results.join("\n"), expectsChecks && (run.outcome === "passed" || run.outcome === "failed"))}
      {refs.length > 0 && row(tr("참조 산출물", "References"), refs.join("\n"))}
      {row(tr("실행 로그", "Run log"), log.length ? <code>{log.join("\n")}</code> : null)}
    </dl>
  );
}

export function ProjectRunEvidence({ item, stage, tr, children }: Props & { children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const retries = stage.retry_reasons ?? [];
  const thread = stageThread(stage);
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
