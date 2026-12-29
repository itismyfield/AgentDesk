import { Bot, CircleCheck, FileCheck2, GitBranch, ListChecks, ScanSearch } from "lucide-react";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { useI18n } from "../../i18n";
import { resolveAgentProfile } from "../agent-avatar/agentProfile";
import { avatarRoster } from "../agent-avatar/botAvatar";
import type { Candidate, PipelineOptions, Project } from "../../api/projects";
import type { WorkflowNode } from "../../kit/pro/workflow-canvas";
import { dependencies, findChoice, modelKey, routes, workOf, type Definition, type Gate, type Stage } from "./pipelineDefinition";

function condition(g: Gate, s: Stage, options: PipelineOptions) {
  const metric = findChoice(workOf(s, options)?.measures, g.measure);
  if (metric?.zero && g.value === 0 && g.op === "==") return metric.zero;
  const name = metric?.label ?? g.measure;
  if (g.value == null) return name;
  if (g.value === true && g.op === "==") return name;
  const value = typeof g.value === "boolean" ? findChoice(options.booleans, String(g.value))?.label
    : g.value?.toLocaleString("ko-KR") + (metric?.unit ?? "");
  return [name, value, g.op === "==" ? "" : findChoice(options.operators, g.op)?.label ?? g.op].filter(Boolean).join(" ");
}

export function summary(s: Stage, options: PipelineOptions) {
  if (s.pass?.length) return s.pass.map(g => condition(g, s, options)).join(" · ");
  if (s.criteria === "acceptance") return "일감의 완료 기준을 모두 충족해요.";
  if (Array.isArray(s.criteria)) return `리뷰 기준 ${s.criteria.length}개를 모두 통과해요.`;
  if (s.run?.decision) return s.run.decision.ask;
  if (s.run?.agent) return Object.values(s.outputs ?? {}).includes("commit") ? "바꾼 코드를 저장해요." : "작업 결과를 제출해요.";
  return workOf(s, options)?.description ?? "작업을 마치면 다음으로 넘어가요.";
}

function StageOwners({ candidates }: { candidates: Candidate[] }) {
  const agents = useWorkspaceAgents();
  const { language, __fromProvider } = useI18n();
  const roster = agents ? avatarRoster(agents) : undefined;
  const owners = new Map<string, { name: string; mark?: string }>();
  for (const { agent, lane } of candidates) {
    if (agent && !owners.has(agent)) owners.set(agent, resolveAgentProfile(agent, __fromProvider ? language : "ko", agents, roster));
    else if (!agent && lane) owners.set("lane:" + lane, { name: lane });
  }
  if (!owners.size) return <>담당 미지정</>;
  const people = [...owners.values()];
  const label = people.map(person => person.name).join(" · ");
  return <span className="flex max-w-[192px] items-center gap-1 text-xs font-medium normal-case tracking-normal" title={label}>
    <span className="sr-only">담당 {label}</span>
    {people.slice(0, 2).map(({ name, mark }, i) =>
      <span key={i} aria-hidden className="flex min-w-0 items-center gap-1">
        {mark && <img alt="" draggable={false} className="size-5 shrink-0" src={mark} />}
        <span className="truncate">{name.replace(/\s+(에이전트|agent)$/i, "")}</span>
      </span>)}
    {people.length > 2 && <span aria-hidden className="shrink-0">+{people.length - 2}</span>}
  </span>;
}

export function graph(def: Definition, options: PipelineOptions, counts: Project["stage_counts"], errors: Map<string, string>) {
  const { rows, parents, before } = dependencies(def.stages);
  const node = (s: Stage): WorkflowNode => {
    const count = counts.find(c => c.board_stage === s.id)?.count ?? 0;
    const agent = s.run?.agent;
    const role = findChoice(options.roles, agent);
    const providers = agent && def.roles?.[agent]?.map(by => findChoice(role?.models, modelKey(by))?.provider ?? by.provider);
    const action = workOf(s, options);
    const routesByClass = Object.entries(routes(s)).sort(([a], [b]) => Number(a === "default") - Number(b === "default"));
    const title = s.name || "이름을 적어 주세요";
    const who = agent ? [role?.label ?? agent, ...new Set(providers || [])].join(" · ")
      : s.run?.decision ? "사람이 결정해요" : action?.label ?? s.run?.tool;
    return {
      id: s.id, title, parents: parents(s.id), kind: agent ? "agent" : "tool",
      tag: agent ? <StageOwners candidates={def.roles?.[agent] ?? []} /> : s.run?.decision ? "사람이 결정해요" : "서버가 자동으로 해요",
      status: `일감 ${count}개`, active: count > 0, error: errors.get(s.id),
      icon: agent ? (s.judges ? <ScanSearch /> : <Bot />) : s.judges ? <ListChecks /> : s.run?.decision ? <FileCheck2 /> : <GitBranch />,
      description: [who, s.timeout_min != null && `${s.timeout_min}분`].filter(Boolean).join(" · "),
      detail: summary(s, options),
      returns: routesByClass.map(([key, to]) => ({
        to, label: to === s.id ? "여기서 다시 시도" : def.stages.find(t => t.id === to)?.name ?? to,
        reason: key === "default" && routesByClass.length > 1 ? "그 외에는"
          : findChoice(action?.failures, key)?.label ?? findChoice(options.failures, key)?.label ?? key,
      })),
    };
  };
  const palette = options.actions.filter(a => a.value).map(a => ({
    id: a.value, name: a.label, description: a.description, icon: a.measures?.length ? <ListChecks /> : <CircleCheck />,
  }));
  return { rows: rows.map(row => row.map(node)), before, palette };
}
