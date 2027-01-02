import type { Action, Candidate, Choice, Pipeline, PipelineOptions, Role, SharedUse } from "../../api/projects";
import pabcd from "./pabcd.json";

export type Gate = { measure: string; op: string; value: number | boolean | string };
export type Stage = {
  id: string;
  name: string;
  level?: Candidate["level"];
  run: { agent?: string; candidates?: Candidate[]; brief?: string; tool?: string; decision?: { ask: string; images?: string[] } };
  needs?: string[];
  judges?: string;
  each?: string;
  candidates?: number;
  outputs?: Record<string, string>;
  on_fail?: string | Record<string, string>;
  pass?: Gate[];
  criteria?: "acceptance" | { id: string; text: string }[];
  skip_if?: unknown;
  timeout_min?: number;
  resource?: string;
};
export type Definition = { pipeline?: string; stages: Stage[]; roles?: Record<string, Candidate[]> };
export type { SharedUse } from "../../api/projects";
export type Editable = Pipeline & { options?: PipelineOptions; updates?: { name: string; revision: number }[] };
export type SharedRequest = { definition: Omit<Definition, "stages"> & { stages: (Stage | { use: SharedUse })[] }; detach?: string[] };

export const sharedId = (name: string) => "$shared:" + name;
export const boundStageIds = (group: SharedUse) => group.stages.map(id => group.bind[id] ?? id);
export const sharedByStage = (uses: SharedUse[]) => new Map(uses.flatMap(group => boundStageIds(group).map(id => [id, group] as const)));

export function sharedRequest(def: Definition, group: SharedUse, previous?: SharedUse): SharedRequest {
  const remove = new Set(previous ? boundStageIds(previous) : []);
  const stages: SharedRequest["definition"]["stages"] = [];
  let inserted = false;
  for (const stage of def.stages) {
    if (!remove.has(stage.id)) stages.push(stage);
    else if (!inserted) { stages.push({ use: group }); inserted = true; }
  }
  if (!inserted) stages.push({ use: group });
  return { definition: { ...def, stages } };
}

export function stageLinks(stage: Stage) {
  return [...new Set([...stage.needs ?? [], stage.judges, stage.each?.split(".")[0],
    ...(typeof stage.on_fail === "string" ? [stage.on_fail] : Object.values(stage.on_fail ?? {}))].filter((id): id is string => !!id))];
}

export const EMPTY_DRAFT = "$blank";
export const PABCD_DRAFT = "$pabcd";
export const isCanvasDraft = (source: string) => source === EMPTY_DRAFT || source === PABCD_DRAFT;

export function freshDefinition(source: string): Definition {
  return source === PABCD_DRAFT
    ? structuredClone(pabcd) as Definition
    : { pipeline: "draft", stages: [], roles: { implementer: [] } };
}

export function draftProblems(def: Definition, offered: PipelineOptions): string[] {
  const options = optionsFor(def, offered);
  const missing = new Set<string>();
  if (!def.stages.length) missing.add("단계를 추가해 주세요.");
  for (const s of def.stages) {
    if (!s.name.trim()) missing.add("단계 이름을 적어 주세요.");
    if (s.run.agent) {
      const candidates = candidatesOf(def, s);
      const role = findChoice(options.roles, s.run.agent);
      if (!candidates.length || candidates.some(c => !findChoice(role?.models, modelKey(c)))) {
        missing.add(`${s.name}: 사용할 담당 후보를 선택해 주세요.`);
      }
      if (Array.isArray(s.criteria) && s.criteria.some(c => !c.text.trim())) missing.add(`${s.name}: 승인 조건을 적어 주세요.`);
    } else if (s.run.tool && !findChoice(options.actions, s.run.tool)) {
      missing.add(`${s.name}: 작업 공간에 ${s.run.tool} 도구가 필요해요.`);
    }
    if (s.pass?.some(g => g.value == null || !findChoice(workOf(s, options)?.measures, g.measure))) {
      missing.add(`${s.name}: 사용할 수 있는 합격 조건을 채워 주세요.`);
    }
  }
  return [...missing];
}

export function stagesOf(pipeline: Pipeline): Stage[] | null {
  const stages = (pipeline.definition as Definition | undefined)?.stages;
  return Array.isArray(stages) && stages.every(s => typeof s?.id === "string" && typeof s.name === "string") ? stages : null;
}

export const findChoice = <T extends Choice>(items: T[] | undefined, value?: string) => items?.find(item => item.value === value);
export const workOf = (s: Stage, options: PipelineOptions) => findChoice(options.actions, s.run?.agent ? "" : s.run?.tool);

export function routes(s: Stage) {
  const routes = typeof s.on_fail === "string" ? { default: s.on_fail } : s.on_fail;
  return { ...routes, default: routes?.default ?? s.judges ?? s.id };
}

export function targets(stages: Stage[], options: PipelineOptions) {
  return stages.map(s => ({
    value: s.id, label: s.name || s.id,
    description: findChoice(options.stages, s.id)?.description ?? workOf(s, options)?.description ?? "",
  }));
}

export function newStage(stages: Stage[], action: Action, parent?: string): Stage {
  let i = stages.length + 1;
  while (stages.some(s => s.id === `stage-${i}`)) i++;
  const base = { id: `stage-${i}`, name: action.label, run: { tool: action.value } };
  const source = stages.find(s => s.id === parent);
  const maker = source?.judges ?? parent ?? stages.find(s => !s.judges)?.id;
  const needs = parent ? [parent] : [];
  return action.measures?.length && maker
    ? { ...base, judges: maker, ...(maker !== parent && { needs }) }
    : { ...base, outputs: action.outputs, needs };
}

export function changeWork(s: Stage, action: Action, options: PipelineOptions): Stage {
  if (workOf(s, options) === action) return s;
  const next = { ...s };
  if (action.value) {
    next.run = { tool: action.value };
    delete next.resource;
    delete next.skip_if;
    delete next.criteria;
    if (s.pass) next.pass = s.pass.filter(g => findChoice(action.measures, g.measure));
  } else {
    next.run = { agent: options.roles[0].value, brief: "" };
    delete next.pass;
    if (s.judges) next.criteria = "acceptance";
  }
  return next;
}

export const modelKey = (by: Candidate) => [by.agent, by.provider, by.model, by.effort].join("/");

export const candidatesOf = (def: Definition, s: Stage) => s.run?.candidates ?? def.roles?.[s.run?.agent ?? ""] ?? [];

export function setCandidates(def: Definition, s: Stage, list: Candidate[], own = !!s.run.candidates): Definition {
  return own
    ? { ...def, stages: def.stages.map(t => t.id === s.id ? { ...t, run: { ...t.run, candidates: list } } : t) }
    : { ...def, roles: { ...def.roles, [s.run.agent!]: list } };
}

export function optionsFor(def: Definition, options: PipelineOptions): PipelineOptions {
  return { ...options, roles: options.roles.map(role => {
    const models = new Map(role.models.map(m => [m.value, m]));
    const stages = def.stages.filter(s => s.run?.agent === role.value);
    for (const by of [...def.roles?.[role.value] ?? [], ...stages.flatMap(s => s.run.candidates ?? [])]) {
      const { agent, provider, model, effort } = by;
      const same = role.models.find(m => m.by.agent === agent && m.by.provider === provider);
      if (same && !models.has(modelKey(by))) models.set(modelKey(by), { ...same, value: modelKey(by), by: { agent, provider, model, effort } });
    }
    return { ...role, models: [...models.values()] };
  }) };
}

export function changeAgent(def: Definition, s: Stage, models: Role["models"], agent: string, main?: string): Definition {
  const own = models.map(m => m.by).filter(by => by.agent === agent);
  const first = own.find(by => by.provider === main) ?? own[0];
  const before = candidatesOf(def, s);
  if (before.length && before.every(c => c.agent === agent)) return def;
  const moved = before.map(c => own.some(by => by.provider === c.provider)
    ? { ...c, agent, lane: undefined }
    : { ...c, lane: undefined, model: undefined, effort: undefined, ...first });
  const list = moved.filter((c, i) => moved.findIndex(o => modelKey(o) === modelKey(c) && o.level === c.level && o.rework === c.rework) === i);
  return setCandidates(def, s, list.length ? list : [{ ...first }], !!s.run.candidates || before.length > 0);
}

export function dependencies(stages: Stage[]) {
  const byId = new Map(stages.map(s => [s.id, s]));
  const checks = (id: string) => stages.filter(c => c.judges === id);
  const waits = new Map<string, Set<string>>();
  for (const s of stages) {
    const ids = new Set(s.needs);
    if (s.each) ids.add(s.each.split(".")[0]);
    if (s.judges) {
      ids.add(s.judges + "!");
      if ((byId.get(s.judges)?.candidates ?? 1) > 1) {
        for (const test of checks(s.judges).filter(c => c.run?.tool)) {
          if (test.id === s.id) break;
          ids.add(test.id);
        }
      }
      waits.set(s.id, ids);
    } else {
      waits.set(s.id + "!", ids);
      const finished = new Set([s.id + "!", ...checks(s.id).map(c => c.id)]);
      for (const id of s.needs ?? []) {
        const judged = byId.get(id)?.judges;
        if (judged) finished.add(judged);
      }
      waits.set(s.id, finished);
    }
  }
  const start = (id: string) => byId.get(id)?.judges ? id : id + "!";
  const ancestors = (node: string, seen = new Set<string>()) => {
    for (const id of waits.get(node) ?? []) {
      if (!seen.has(id)) ancestors(id, seen.add(id));
    }
    return seen;
  };
  const earlier = new Map(stages.map(s => [s.id, ancestors(start(s.id))]));
  const before = (id: string, target: string) => earlier.get(id)?.has(start(target)) ?? false;
  const links = new Map(stages.map(s => {
    const all = stages.map(t => t.id).filter(id => id !== s.id && before(s.id, id));
    return [s.id, all.filter(p => !all.some(q => q !== p && before(q, p) && !before(p, q)))];
  }));
  const parents = (id: string) => links.get(id) ?? [];
  const rows: Stage[][] = [];
  const remaining = new Set(stages.map(s => s.id));
  while (remaining.size) {
    const row = stages.filter(s => remaining.has(s.id) && parents(s.id).every(p => !remaining.has(p)));
    if (!row.length) {
      rows.push(...stages.filter(s => remaining.has(s.id)).map(s => [s]));
      break;
    }
    rows.push(row);
    row.forEach(s => remaining.delete(s.id));
  }
  return { rows, parents, before };
}
