import { Minus } from "lucide-react";
import type { Choice, PipelineOptions } from "../../api/projects";
import { Button } from "../../kit/free/button-clean";
import { IconButton } from "../../kit/free/icon-button-clean";
import { Select } from "../../kit/free/select-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { TextField } from "../../kit/free/text-field-clean";
import {
  changeModel, changeWork, findChoice, modelKey, routes, targets, workOf, type Definition, type Gate, type Stage,
} from "./pipelineDefinition";
import { summary } from "./pipelineGraph";

function Pick({ label, value, choices, set }: {
  label: string; value?: string; choices: Choice[]; set: (value: string) => void;
}) {
  return <Select label={label} aria-label={label} value={value ?? null} options={choices} onChange={set}
    placeholder={value || "고르세요"} disabled={!choices.length} />;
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
        <Pick label="측정값" value={g.measure} choices={measures} set={value => {
          if (value !== g.measure) update(i, gate(value));
        }} />
        <Remove label={`조건 ${i + 1} 삭제`} onClick={() => patch({ pass: gates.filter((_, at) => at !== i) })} />
      </div>
      <div className="grid grid-cols-2 gap-2">
        <Pick label="비교" value={g.op} choices={typeof g.value === "boolean" ? options.operators.filter(op => op.value === "==") : options.operators} set={op => update(i, { op })} />
        {typeof g.value === "boolean"
          ? <Pick label="기준" value={String(g.value)} choices={options.booleans} set={v => update(i, { value: v === "true" })} />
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
}

export function PipelineStageFields({ def, s, options, edit, replace, before, connect, creating = false }: Props) {
  const patch = (changes: Partial<Stage>) => replace({ ...s, ...changes });
  const action = workOf(s, options);
  const agent = s.run?.agent;
  const role = findChoice(options.roles, agent);
  const needs = s.needs ?? [];
  const stages = targets(def.stages, options);
  const makers = stages.filter(t => !def.stages.find(m => m.id === t.value)?.judges);
  const earlier = stages.filter(t => t.value !== s.id);
  const available = earlier.filter(t => !needs.includes(t.value) && t.value !== s.judges);
  const following = earlier.filter(t => {
    const next = def.stages.find(n => n.id === t.value)!;
    return !before(t.value, s.id) && (next.needs?.length ?? 0) < 10;
  });
  const returns = routes(s);
  const allowed = stages.filter(t => t.value === s.id || (makers.includes(t) && before(s.id, t.value)));
  const classes = action?.failures?.filter(c => !(c.value in returns)) ?? [];
  return <>
    <TextField label="표시 이름" aria-label="표시 이름" value={s.name} maxLength={60} onChange={e => patch({ name: e.target.value })} />
    {s.run?.decision ? <span>사람이 결정해요 · {s.run.decision.ask}</span> :
      <Pick label="하는 일" value={action?.value ?? s.run?.tool} choices={options.actions}
        set={id => replace(changeWork(s, findChoice(options.actions, id)!, options))} />}
    {agent && <>
      <TextArea label="지시문" aria-label="지시문" value={s.run.brief ?? ""} minRows={3} maxRows={12}
        onChange={e => patch({ run: { ...s.run, brief: e.target.value } })} />
      <div className={section}>
        <h4>담당</h4>
        <Pick label="맡을 역할" value={agent} choices={options.roles} set={value => patch({ run: { ...s.run, agent: value } })} />
        {role && def.roles?.[agent]?.map((by, i, slots) => {
          const slot = by.level === "top" ? "가장 어려운 일감" : by.level ?? "기본";
          return <Pick key={i} label={slots.length > 1 ? `모델 · ${slot}` : "모델"} value={modelKey(by)} choices={role.models}
            set={value => edit(changeModel(def, agent, i, findChoice(role.models, value)!.by))} />;
        })}
        {creating && role && <Pick label="담당 후보 추가" choices={role.models.filter(model => !def.roles?.[agent]?.some(c => modelKey(c) === model.value))}
          set={value => {
            const chosen = findChoice(role.models, value);
            if (chosen) edit({ ...def, roles: { ...def.roles, [agent]: [...def.roles?.[agent] ?? [], structuredClone(chosen.by)] } });
          }} />}
        {creating && def.roles?.[agent]?.map((by, i) => <Remove key={i} label={`담당 후보 ${i + 1} 삭제`}
          onClick={() => edit({ ...def, roles: { ...def.roles, [agent]: def.roles![agent].filter((_, index) => index !== i) } })} />)}
        {creating && !role?.models.length && <span>이 작업 공간에서 선택할 담당 후보가 없어요.</span>}
        <span className="text-xs text-[var(--fg-muted)]">모델을 바꾸면 같은 역할을 맡긴 모든 단계에 적용돼요.</span>
      </div>
    </>}
    <div className={section}>
      <h4>시작 조건</h4>
      {s.judges && <Pick label="검사할 결과를 내는 단계" value={s.judges} choices={makers.filter(t => t.value !== s.id)}
        set={judges => patch({ judges })} />}
      {s.each && <span>{findChoice(stages, s.each.split(".")[0])?.label}에서 나온 항목마다 실행해요.</span>}
      {needs.map((id, i) => <div className={pair} key={i}>
        <Pick label={i ? "함께 끝나야 하는 단계" : "먼저 끝나야 하는 단계"} value={id}
          choices={earlier.filter(t => t.value === id || available.includes(t))}
          set={value => patch({ needs: needs.map((p, at) => i === at ? value : p) })} />
        <Remove label={`${findChoice(stages, id)?.label} 연결 끊기`} onClick={() => patch({ needs: needs.filter(p => p !== id) })} />
      </div>)}
      {!needs.length && !s.judges && !s.each && <span>바로 시작해요.</span>}
      {!!available.length && needs.length < 10 && <Pick label="앞 단계 추가" choices={available} set={id => patch({ needs: [...needs, id] })} />}
    </div>
    {!!following.length && <Pick label="다음 단계 연결" choices={following} set={to => connect(s.id, to)} />}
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
          <Pick label={label} value={target} choices={allowed}
            set={id => patch({ on_fail: typeof s.on_fail === "string" ? id : { ...returns, [key]: id } })} />
          {key !== "default" && <Remove label={`${label} 삭제`} onClick={() =>
            patch({ on_fail: Object.fromEntries(Object.entries(returns).filter(([k]) => k !== key)) })} />}
        </div>;
      })}
      {!!classes.length && <Pick label="실패 이유 추가" choices={classes}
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
  </>;
}
