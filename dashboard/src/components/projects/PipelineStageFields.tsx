import { Minus } from "lucide-react";
import type { Candidate, PipelineOptions } from "../../api/projects";
import type { UiLanguage } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { Select, type SelectOption } from "../../kit/free/select-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { TextField } from "../../kit/free/text-field-clean";
import type { Agent } from "../../types";
import {
  candidatesOf, changeAgent, changeWork, findChoice, modelKey, routes, setCandidates, targets, workOf, type Definition, type Gate, type Stage,
} from "./pipelineDefinition";
import { faces, summary } from "./pipelineGraph";

function Choose({ label, value, choices, set, empty = "고르세요" }: {
  label: string; value?: string; choices: SelectOption[]; set: (value: string) => void; empty?: string;
}) {
  return <Select label={label} aria-label={label} value={value ?? null} options={choices} onChange={set}
    placeholder={value || empty} disabled={!choices.length} />;
}

function Remove({ label, onClick }: { label: string; onClick: () => void }) {
  return <IconButton variant="ghost" size="sm" icon={<Minus aria-hidden />} label={label} onClick={onClick} />;
}

const section = "aui-workflow-builder-section";
const pair = "grid grid-cols-[minmax(0,1fr)_auto] items-end gap-1";

function Gates({ s, options, patch, creating }: { s: Stage; options: PipelineOptions; patch: (changes: Partial<Stage>) => void; creating: boolean }) {
  const measures = workOf(s, options)?.measures ?? [];
  const gates = s.pass ?? [];
  const update = (index: number, changes: Partial<Gate>) =>
    patch({ pass: gates.map((g, i) => i === index ? { ...g, ...changes } : g) });
  const gate = (measure: string) => ({ measure, op: options.operators[0].value,
    value: findChoice(measures, measure)?.boolean ? true : 0 });
  return <div className={section}>
    <h4>합격 조건{gates.length > 1 || Array.isArray(s.criteria) ? " · 모두 충족" : ""}</h4>
    {Array.isArray(s.criteria) ? s.criteria.map((c, i) => creating
      ? <TextField key={c.id} label={`승인 조건 ${i + 1}`} aria-label={`승인 조건 ${i + 1}`} value={c.text}
        onChange={e => patch({ criteria: (s.criteria as { id: string; text: string }[]).map(x => x.id === c.id ? { ...x, text: e.target.value } : x) })} />
      : <span key={c.id}>{i + 1}. {c.text}</span>)
      : !gates.length && <span>{summary(s, options)}</span>}
    {gates.map((g, i) => <div className="grid gap-2" key={i}>
      <div className={pair}>
        <Choose label="측정값" value={g.measure} choices={measures} set={value => {
          if (value !== g.measure) update(i, gate(value));
        }} />
        <Remove label={`조건 ${i + 1} 삭제`} onClick={() => patch({ pass: gates.filter((_, at) => at !== i) })} />
      </div>
      <div className="grid grid-cols-2 gap-2">
        <Choose label="비교" value={g.op} choices={typeof g.value === "boolean" ? options.operators.filter(op => op.value === "==") : options.operators} set={op => update(i, { op })} />
        {typeof g.value === "boolean"
          ? <Choose label="기준" value={String(g.value)} choices={options.booleans} set={v => update(i, { value: v === "true" })} />
          : typeof g.value === "string" ? <span>기준 · {g.value}</span>
          : <TextField type="number" step="any" label="기준" aria-label="기준" value={g.value ?? ""}
            onChange={e => update(i, { value: e.target.value === "" ? undefined : e.target.valueAsNumber })} />}
      </div>
    </div>)}
    {s.judges && measures.length > 0 && <Button variant="secondary" size="sm"
      onClick={() => patch({ pass: [...gates, gate(measures[0].value)] })}>합격 조건 추가</Button>}
    {s.skip_if != null && <span>서버가 리뷰 생략을 허용하면 이 단계를 건너뛰어요.</span>}
  </div>;
}

interface Props {
  def: Definition;
  s: Stage;
  options: PipelineOptions;
  before: (id: string, target: string) => boolean;
  connect: (from: string, to: string) => void;
  edit: (next: Definition) => void;
  replace: (next: Stage) => void;
  creating?: boolean;
  readonlyStage?: boolean;
  linkedStages?: ReadonlySet<string>;
  roster: Agent[];
  language: UiLanguage;
}

function Assignment({ def, s, options, edit, patch, creating, roster, language }:
  Pick<Props, "def" | "s" | "options" | "edit" | "creating" | "roster" | "language"> & { patch: (changes: Partial<Stage>) => void }) {
  const id = s.run.agent!;
  const models = findChoice(options.roles, id)?.models ?? [];
  const slots = candidatesOf(def, s);
  const agents = [...new Set(slots.flatMap(by => by.agent ?? []))];
  const used = new Set(def.stages.flatMap(t => candidatesOf(def, t)).map(by => by.agent));
  const people = faces([...new Set(models.flatMap(m => m.by.agent ?? []))], roster, language)
    .sort((a, b) => Number(used.has(b.id)) - Number(used.has(a.id)));
  const others = def.stages.filter(t => t.id !== s.id && t.run?.agent === id && !t.run.candidates).length;
  const list = (near: Candidate["agent"][]) => [...models]
    .sort((a, b) => Number(near.includes(b.by.agent)) - Number(near.includes(a.by.agent)))
    .map(m => ({ value: m.value, label: [m.provider, m.by.model ?? "기본 모델", m.by.effort].filter(Boolean).join(" · "),
      description: [...new Set([people.find(p => p.id === m.by.agent)?.name, m.by.agent])].filter(Boolean).join(" · ") }));
  const spare = list(agents).filter(m => !slots.some(by => modelKey(by) === m.value));
  return <div className={section}>
    <h4>담당</h4>
    <Choose label="에이전트" value={agents.length === 1 ? agents[0] : undefined} empty={agents.length ? "여러 에이전트" : undefined}
      choices={people.map(({ id: value, name, face }) => ({ value, label: name, description: name === value ? undefined : value, icon: face }))}
      set={agent => edit(changeAgent(def, s, models, agent, roster.find(a => a.id === agent)?.cli_provider))} />
    {slots.map((by, i) => {
      const level = by.level === "top" ? "가장 어려운 일감" : by.level ?? "기본";
      const label = ["모델", slots.length > 1 && level, agents.length > 1 && people.find(p => p.id === by.agent)?.name].filter(Boolean).join(" · ");
      const pick = <Choose key={i} label={label} value={modelKey(by)} choices={list([by.agent])}
        set={value => {
          const { agent, provider, model, effort } = findChoice(models, value)!.by;
          edit(setCandidates(def, s, slots.map((c, at) => at === i ? { ...c, lane: undefined, agent, provider, model, effort } : c)));
        }} />;
      return creating && (slots.length > 1 || !s.run.candidates) ? <div key={i} className={pair}>{pick}<Remove label={`담당 후보 ${i + 1} 삭제`}
        onClick={() => edit(setCandidates(def, s, slots.filter((_, at) => at !== i)))} /></div> : pick;
    })}
    {creating && !!spare.length && <Choose label="모델 추가" choices={spare}
      set={value => edit(setCandidates(def, s, [...slots, { ...findChoice(models, value)!.by }]))} />}
    {!models.length && <span>고를 수 있는 에이전트가 없어요.</span>}
    <Choose label="맡을 역할" value={id} choices={options.roles} set={agent => patch({ run: { ...s.run, agent } })} />
    {s.run.candidates ? !!def.roles?.[id]?.length && <Button variant="secondary" size="sm" onClick={() => patch({ run: { ...s.run, candidates: undefined } })}>역할 기본값으로</Button>
      : !!slots.length && others > 0 && <span className="text-xs text-[var(--fg-muted)]">
        에이전트를 바꾸면 이 단계만 바뀌어요. 모델을 바꾸면 그 에이전트까지 같은 역할의 다른 단계 {others}개에도 적용돼요.
      </span>}
  </div>;
}

export function PipelineStageFields({ def, s, options, edit, replace, before, connect, creating = false, roster, language, readonlyStage = false, linkedStages = new Set() }: Props) {
  const patch = (changes: Partial<Stage>) => replace({ ...s, ...changes });
  const action = workOf(s, options);
  const agent = s.run?.agent;
  const needs = s.needs ?? [];
  const stages = targets(def.stages, options);
  const makers = stages.filter(t => !def.stages.find(m => m.id === t.value)?.judges);
  const earlier = stages.filter(t => t.value !== s.id);
  const available = earlier.filter(t => !needs.includes(t.value) && t.value !== s.judges);
  const following = earlier.filter(t => {
    const next = def.stages.find(n => n.id === t.value)!;
    return !linkedStages.has(t.value) && !next.needs?.includes(s.id) && !before(t.value, s.id) && (next.needs?.length ?? 0) < 10;
  });
  const returns = routes(s);
  const allowed = stages.filter(t => t.value === s.id || (makers.includes(t) && before(s.id, t.value)));
  const classes = action?.failures?.filter(c => !(c.value in returns)) ?? [];
  return <>
    {readonlyStage && <span>가져온 단계는 읽기만 할 수 있어요. 연결을 바꾸거나 떼어 내세요.</span>}
    <fieldset disabled={readonlyStage} className="grid min-w-0 grid-cols-1 gap-4 border-none p-0">
    <TextField label="표시 이름" aria-label="표시 이름" value={s.name} maxLength={60} onChange={e => patch({ name: e.target.value })} />
    {s.run?.decision ? <span>사람이 결정해요 · {s.run.decision.ask}</span> :
      <Choose label="하는 일" value={action?.value ?? s.run?.tool} choices={options.actions}
        set={id => replace(changeWork(s, findChoice(options.actions, id)!, options))} />}
    {agent && <>
      <TextArea label="지시문" aria-label="지시문" value={s.run.brief ?? ""} minRows={3} maxRows={12}
        onChange={e => patch({ run: { ...s.run, brief: e.target.value } })} />
      <Assignment {...{ def, s, options, edit, patch, creating, roster, language }} />
    </>}
    <div className={section}>
      <h4>시작 조건</h4>
      {s.judges && <Choose label="검사할 결과를 내는 단계" value={s.judges} choices={makers.filter(t => t.value !== s.id)}
        set={judges => patch({ judges })} />}
      {s.each && <span>{findChoice(stages, s.each.split(".")[0])?.label}에서 나온 항목마다 실행해요.</span>}
      {needs.map((id, i) => <div className={pair} key={i}>
        <Choose label={i ? "함께 끝나야 하는 단계" : "먼저 끝나야 하는 단계"} value={id}
          choices={earlier.filter(t => t.value === id || available.includes(t))}
          set={value => patch({ needs: needs.map((p, at) => i === at ? value : p) })} />
        <Remove label={`${findChoice(stages, id)?.label} 연결 끊기`} onClick={() => patch({ needs: needs.filter(p => p !== id) })} />
      </div>)}
      {!needs.length && !s.judges && !s.each && <span>바로 시작해요.</span>}
      {!!available.length && needs.length < 10 && <Choose label="앞 단계 추가" choices={available} set={id => patch({ needs: [...needs, id] })} />}
    </div>
    {creating && s.outputs && <div className={section}>
      <h4>결과물</h4>
      {Object.entries(s.outputs).map(([name, kind]) => <span key={name}>{name} · {kind}</span>)}
    </div>}
    <Gates s={s} options={options} patch={patch} creating={creating} />
    <div className={section}>
      <h4>실패했을 때</h4>
      {Object.entries(returns).map(([key, target]) => {
        const label = key === "default" ? "돌아갈 단계"
          : findChoice(action?.failures, key)?.label ?? findChoice(options.failures, key)?.label ?? key;
        return <div key={key} className={pair}>
          <Choose label={label} value={target} choices={allowed}
            set={id => patch({ on_fail: typeof s.on_fail === "string" ? id : { ...returns, [key]: id } })} />
          {key !== "default" && <Remove label={`${label} 삭제`} onClick={() =>
            patch({ on_fail: Object.fromEntries(Object.entries(returns).filter(([k]) => k !== key)) })} />}
        </div>;
      })}
      {!!classes.length && <Choose label="실패 이유 추가" choices={classes}
        set={key => patch({ on_fail: { ...returns, [key]: returns.default } })} />}
      <TextField label="시간 제한 (분)" aria-label="시간 제한 (분)" type="number" min={0} step={1} value={s.timeout_min ?? ""}
        onChange={e => patch({ timeout_min: e.target.value === "" ? undefined : e.target.valueAsNumber })} />
      {agent && <TextField label="자원 이름" aria-label="자원 이름" value={s.resource ?? ""}
        onChange={e => {
          const next = { ...s };
          if (e.target.value.trim()) next.resource = e.target.value;
          else delete next.resource;
          replace(next);
        }} />}
    </div>
    </fieldset>
    {!!following.length && <Choose label="다음 단계 연결" choices={following} set={to => connect(s.id, to)} />}
  </>;
}
