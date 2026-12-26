import type { Action, Choice, Pipeline, PipelineOptions } from "../../api/projects";

export type Gate = { measure: string; op: string; value: number | boolean | string };
export type Candidate = { provider: string; model?: string; level?: string; lane?: string; agent?: string; effort?: string; rework?: boolean };
export type Stage = {
  id: string;
  name: string;
  run: { agent?: string; brief?: string; tool?: string; decision?: { ask: string } };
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
};
export type Definition = { stages: Stage[]; roles?: Record<string, Candidate[]> };
export type Editable = Pipeline & { options?: PipelineOptions };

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

export function modelIndex(candidates: Candidate[], by: Candidate) {
  return candidates.findIndex(c => c.lane === by.lane && c.agent === by.agent && c.provider === by.provider
    && c.model === by.model && c.effort === by.effort);
}

export function changeModel(def: Definition, role: string, index: number, chosen: Candidate): Definition {
  const list = def.roles![role].map((c, i) => i !== index ? c : {
    ...c, agent: chosen.agent, lane: chosen.lane, provider: chosen.provider, model: chosen.model, effort: chosen.effort,
  });
  return { ...def, roles: { ...def.roles, [role]: list } };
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
