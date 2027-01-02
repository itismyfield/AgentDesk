import { Bot, CircleCheck, FileCheck2, GitBranch, ListChecks, ScanSearch } from "lucide-react";
import type { PipelineOptions, Project } from "../../api/projects";
import type { UiLanguage } from "../../i18n";
import type { WorkflowNode } from "../../kit/pro/workflow-canvas";
import type { Agent } from "../../types";
import { avatarRoster } from "../agent-avatar/botAvatar";
import { resolveRoutineAgent } from "../dashboard/routineBoard";
import { candidatesOf, dependencies, findChoice, modelKey, routes, workOf, sharedByStage, sharedId, boundStageIds, type Definition, type Gate, type Stage, type SharedUse } from "./pipelineDefinition";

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

export function faces(ids: string[], agents: Agent[], language: UiLanguage) {
  const roster = avatarRoster(agents);
  return ids.map(id => {
    const { name, mark } = resolveRoutineAgent(id, language, agents, roster);
    return { id, name, face: <img src={mark} alt="" className="size-4 shrink-0" /> };
  });
}

function assignees(def: Definition, s: Stage, agents: Agent[], language: UiLanguage) {
  const ids = [...new Set(candidatesOf(def, s).flatMap(({ agent }) => agent ?? []))];
  if (!ids.length) return "에이전트가 해요";
  return <span className="inline-flex flex-wrap items-center gap-x-2 gap-y-0.5 normal-case">{faces(ids, agents, language)
    .map(({ id, name, face }) => <span key={id} className="inline-flex items-center gap-1">{face}{name}</span>)}</span>;
}

export function graph(def: Definition, options: PipelineOptions, counts: Project["stage_counts"], errors: Map<string, string>, agents: Agent[], language: UiLanguage, uses: SharedUse[] = [], expanded: ReadonlySet<string> = new Set()) {
  const { rows, parents, before } = dependencies(def.stages);
  const linked = sharedByStage(uses);
  const node = (s: Stage): WorkflowNode => {
    const count = counts.find(c => c.board_stage === s.id)?.count ?? 0;
    const agent = s.run?.agent;
    const role = findChoice(options.roles, agent);
    const providers = agent && candidatesOf(def, s).map(by => findChoice(role?.models, modelKey(by))?.provider ?? by.provider);
    const action = workOf(s, options);
    const routesByClass = Object.entries(routes(s)).sort(([a], [b]) => Number(a === "default") - Number(b === "default"));
    const title = s.name || "이름을 적어 주세요";
    const who = agent ? [role?.label ?? agent, ...new Set(providers || [])].join(" · ")
      : s.run?.decision ? "사람이 결정해요" : action?.label ?? s.run?.tool;
    return {
      id: s.id, title, parents: parents(s.id), kind: agent ? "agent" : "tool",
      tag: linked.has(s.id) ? linked.get(s.id)!.name : agent ? assignees(def, s, agents, language) : "서버가 자동으로 해요",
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
  const stageNodes = rows.flat().map(node);
  const groups = new Map<string, SharedUse>();
  const mapped = new Map<string, string>();
  const layout = () => {
    const ids = [...new Set(stageNodes.map(n => mapped.get(n.id) ?? n.id))];
    const assigned = new Map(ids.map(id => [id, new Set<string>()]));
    for (const n of stageNodes) {
      const id = mapped.get(n.id) ?? n.id;
      for (const p of n.parents) {
        const parent = mapped.get(p) ?? p;
        if (parent !== id) assigned.get(id)!.add(parent);
      }
    }
    const remaining = new Set(ids);
    const layers: string[][] = [];
    while (remaining.size) {
      const layer = [...remaining].filter(id => [...assigned.get(id)!].every(p => !remaining.has(p)));
      if (!layer.length) return null;
      layers.push(layer);
      layer.forEach(id => remaining.delete(id));
    }
    return { layers, assigned };
  };
  for (const use of uses) {
    if (expanded.has(use.name)) continue;
    const ids = boundStageIds(use);
    const positions = ids.map(id => def.stages.findIndex(s => s.id === id));
    if (!ids.length || positions.includes(-1) || Math.max(...positions) - Math.min(...positions) + 1 !== ids.length) continue;
    const group = sharedId(use.name);
    ids.forEach(id => mapped.set(id, group));
    if (layout()) groups.set(group, use);
    else ids.forEach(id => mapped.delete(id));
  }
  const placed = layout();
  if (!groups.size || !placed) return { rows: rows.map(row => row.map(node)), before, palette, groups };
  const display = new Map(stageNodes.map(n => [n.id, {
    ...n,
    returns: n.returns.map(r => ({ ...r, to: mapped.get(r.to) ?? r.to })),
  }]));
  for (const [id, use] of groups) {
    const own = boundStageIds(use);
    const count = counts.filter(c => own.includes(c.board_stage)).reduce((total, c) => total + c.count, 0);
    display.set(id, {
      id, title: use.name, kind: "tool", icon: <GitBranch />, tag: "가져온 묶음",
      description: language === "en" ? `${use.project ?? "Private source"} · Revision ${use.revision} · ${own.length} stages`
        : `${use.project ?? "비공개 원본"} ${use.revision}번째 정의 · 단계 ${own.length}개`,
      detail: language === "en" ? "Open to read stages" : "눌러 안쪽 단계 보기", status: `일감 ${count}개`, active: count > 0,
      parents: [], returns: [],
      error: own.map(stage => errors.get(stage)).filter(Boolean).join(" · ") || undefined,
    });
  }
  return {
    rows: placed.layers.map(row => row.map(id => ({ ...display.get(id)!, parents: [...placed.assigned.get(id)!] }))),
    before, palette, groups,
  };
}
