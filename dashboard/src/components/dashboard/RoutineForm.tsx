import { useId, useState, type FormEvent, type InputHTMLAttributes } from "react";
import { createRoutine, editRoutine, type RoutineCreateFields, type RoutineDisplayRecord, type RoutineEditFields, type RoutineRecord } from "../../api/routines";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import type { TFunction } from "./model";
import type { RoutineLanguage } from "./routineBoard";
import { AI_NAMES } from "./RoutineRunAi";
import { describeRoutineSchedule, formatDateTime, routineEditRefusal, storedRoutineName } from "./routineModel";

interface Props {
  routine?: RoutineRecord;
  language: RoutineLanguage;
  t: TFunction;
  onCancel: () => void;
  onSaved: (saved: RoutineDisplayRecord) => void;
}

const field = "mt-1 block min-h-11 w-full min-w-0 rounded-[var(--r-sm)] border border-[var(--line)] bg-[var(--bg-1)] px-3 text-sm text-[var(--fg)]";

type Kind = "prompt" | "watch" | "script";
type Target = "web" | "mail" | "build";
const PROMPT_LIMIT = 8 * 1024;

export function RoutineForm({ routine, t, language, onCancel, onSaved }: Props) {
  const m = (ko: string, en: string) => t({ ko, en, ja: en, zh: en });
  const fitsLanguage = (text: string) => language !== "ko" || /[가-힣]/.test(text);
  const id = useId();
  const nameId = `${id}-name`;
  const descriptionId = `${id}-description`;
  const descriptionHintId = `${id}-description-hint`;
  const scriptRefId = `${id}-script-ref`;
  const scriptRefHintId = `${id}-script-ref-hint`;
  const executionModeId = `${id}-execution-mode`;
  const executionModeHintId = `${id}-execution-mode-hint`;
  const agentId = `${id}-agent`;
  const scheduleId = `${id}-schedule`;
  const scheduleHintId = `${id}-schedule-hint`;
  const nextRunHintId = `${id}-next-run-hint`;
  const isTestId = `${id}-is-test`;
  const hasScriptDescription = Boolean(routine?.script_description && fitsLanguage(routine.script_description));
  const agents = useWorkspaceAgents();
  const [initial] = useState(() => ({
    name: routine ? storedRoutineName(routine) : "",
    description: routine?.description ?? "",
    is_test: routine?.is_test ?? false,
    execution_mode: routine ? routine.effective_execution_mode ?? "" : "channel",
    agent_id: routine?.agent_id ?? "",
    schedule: routine?.schedule?.trim() ?? "",
  }));
  const [kind, setKind] = useState<Kind>("prompt");
  const [once, setOnce] = useState(false);
  const [target, setTarget] = useState<Target>("web");
  const [expect, setExpect] = useState("changed");
  const creating = routine ? null : kind;
  const needsSchedule = routine ? routine.wake_on_check || routine.script_ref === "builtin/prompt" : kind !== "script";
  const [agent, setAgent] = useState(initial.agent_id);
  const [schedule, setSchedule] = useState(initial.schedule);
  const [mode, setMode] = useState(initial.execution_mode);
  const [ai, setAi] = useState(routine?.provider ?? "");
  const savedAi = { provider: routine?.provider ?? null, model: routine?.model ?? null };
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const chooseKind = (next: Kind) => {
    setKind(next);
    setOnce(false);
    setMode(next === "script" ? "script" : "channel");
    setSchedule(next === "watch" ? "@every 5m" : "");
    setError("");
  };
  const checkInput = (text: (key: string) => string, raw: (key: string) => string, failuresOnly: boolean): Record<string, unknown> => {
    if (target === "mail") return { from_contains: raw("from_contains"), subject_contains: raw("subject_contains") };
    if (target === "build") return once ? { repo: text("repo"), run_id: Number(text("run_id")) } : {
      repo: text("repo"), workflow: text("workflow"),
      ...(text("branch") ? { branch: text("branch") } : {}), ...(failuresOnly ? { failures_only: true } : {}),
    };
    return {
      url: text("url"),
      expect: expect === "contains" ? { contains: raw("contains") } : expect === "status" ? { status: Number(text("status")) } : { changed: true },
    };
  };
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (saving) return;
    const data = new FormData(event.currentTarget);
    const raw = (key: string) => String(data.get(key) ?? "");
    const text = (key: string) => raw(key).trim();
    const name = text("name"), description = text("description"), is_test = data.has("is_test"), execution_mode = text("execution_mode");
    const form = event.currentTarget;
    const refuse = (name: string, reason: string) => {
      setError(reason);
      const wrong = form.elements.namedItem(name) as HTMLInputElement;
      wrong.setCustomValidity(reason);
      wrong.reportValidity();
    };
    const nextSchedule = schedule.trim(), prompt = text("prompt");
    if ((creating === "prompt" ? name !== "" : !routine || name !== initial.name) && (!name || !fitsLanguage(name))) {
      return refuse("name", m("이름을 한국어로 입력해 주세요.", "Enter a name."));
    }
    const checkDescription = creating === "watch" || creating === "script" || (description !== "" && description !== initial.description);
    if (checkDescription && (!description || !fitsLanguage(description) || /[\r\n\u2028\u2029]/.test(description))) {
      return refuse("description", m("언제 무엇을 해 주는지 한국어 한 줄로 입력해 주세요.", "Describe what happens and when in one line."));
    }
    if (routine && needsSchedule && initial.schedule && !nextSchedule) {
      return refuse("schedule", m("예약식을 비우면 다시 실행되지 않아요. 예약식을 입력해 주세요.", "Without a schedule this routine never runs again. Enter a schedule."));
    }
    const blank = Array.from(form.querySelectorAll<HTMLInputElement>("[required][name]")).find(input => !input.value.trim());
    if (blank) return refuse(blank.name, m("이 칸을 채워 주세요.", "Fill in this field."));
    if (new TextEncoder().encode(prompt).length > PROMPT_LIMIT) {
      return refuse("prompt", m("지시문이 너무 길어요. 8 KiB(한글 약 2,700자)까지 쓸 수 있어요.", "The prompt is too long. The limit is 8 KiB."));
    }
    if (creating === "watch" && target === "web" && !/^https:\/\//i.test(text("url"))) {
      return refuse("url", m("https://로 시작하는 주소를 입력해 주세요.", "Enter an address that starts with https://."));
    }
    const chosenAi = mode === "script" ? savedAi : {
      provider: ai || null,
      model: ai && ai !== "auto" ? text("model") || null : null,
    };
    setSaving(true);
    setError("");
    try {
      if (routine) {
        const changes: Partial<RoutineEditFields> = {};
        if (name !== initial.name) changes.name = name;
        if (description !== initial.description) changes.description = description || null;
        if (is_test !== initial.is_test) changes.is_test = is_test;
        if (execution_mode && execution_mode !== initial.execution_mode) changes.execution_mode = execution_mode;
        if (agent !== initial.agent_id) changes.agent_id = agent;
        if (nextSchedule !== initial.schedule) changes.schedule = nextSchedule || null;
        if (chosenAi.provider !== savedAi.provider || chosenAi.model !== savedAi.model) Object.assign(changes, chosenAi);
        if (!Object.keys(changes).length) return onCancel();
        onSaved(await editRoutine(routine.id, changes));
      } else {
        const common = { is_test, execution_mode, agent_id: agent || null, ...(chosenAi.provider ? chosenAi : {}) };
        const fields: RoutineCreateFields = kind === "prompt" ? {
          ...common, ...(name ? { name } : {}), ...(description ? { description } : {}), prompt,
          ...(once ? { next_due_at: new Date(text("next_due_at")).toISOString() } : { schedule: nextSchedule }),
        } : kind === "watch" ? {
          ...common, name, description, schedule: nextSchedule, script_ref: `builtin/watch-${target}`,
          wake_on_check: true, one_shot: once, check_input: checkInput(text, raw, data.has("failures_only")),
        } : { ...common, name, description, script_ref: text("script_ref"), schedule: nextSchedule || null };
        onSaved(await createRoutine(fields));
      }
    } catch (cause) {
      setError(routineEditRefusal(cause, t) ?? m("저장하지 못했어요. 입력한 내용을 확인하고 다시 시도해 주세요.", "Could not save. Check the fields and try again."));
    } finally {
      setSaving(false);
    }
  };

  const fixedTime = !initial.schedule && !schedule.trim() && routine?.next_due_at;
  const scheduleHint = fixedTime
    ? `${m("지정 시각에 한 번", "Once at")} ${formatDateTime(fixedTime, language)}`
    : describeRoutineSchedule(schedule, language);
  const watchNameHint = m("내장 감시는 처음 등록한 이름을 지시문으로 사용해요.", "Built-in checks use the initial name as their instruction.");
  const input = (name: string, label: string, props: InputHTMLAttributes<HTMLInputElement> = {}) => (
    <div key={name}>
      <label htmlFor={`${id}-${name}`} className="block">{label}</label>
      <input id={`${id}-${name}`} className={field} name={name} required {...props} />
    </div>
  );
  const choice = (name: string, label: string, value: string, options: [string, string][], onChoose: (value: string) => void) => (
    <div key={name}>
      <label htmlFor={`${id}-${name}`} className="block">{label}</label>
      <select id={`${id}-${name}`} className={field} name={name} value={value} onChange={e => onChoose(e.target.value)}>
        {options.map(([key, text]) => <option key={key} value={key}>{text}</option>)}
      </select>
    </div>
  );

  return (
    <form onSubmit={save} onInput={event => Array.from(event.currentTarget.elements).forEach(field => (field as HTMLInputElement).setCustomValidity(""))} className="min-w-0 text-sm text-[var(--fg)]">
      <fieldset disabled={saving} className="m-0 flex min-w-0 flex-col gap-4 border-0 p-0">
        {creating && choice("kind", m("무엇을 할까요?", "What should it do?"), kind, [
          ["prompt", m("지시문 보내기", "Send a prompt")],
          ["watch", m("바뀌면 알리기", "Tell me when something changes")],
          ["script", m("스크립트 실행", "Run a script")],
        ], value => chooseKind(value as Kind))}
        {creating === "prompt" && <div>
          <label htmlFor={`${id}-prompt`} className="block">{m("지시문", "Prompt")}</label>
          <textarea
            id={`${id}-prompt`}
            rows={4}
            className={field + " py-2"}
            name="prompt"
            required
            placeholder={m("오늘 할 일을 정리해 줘.", "Summarize what I need to do today.")}
          />
        </div>}
        <div>
          <label htmlFor={nameId} className="block">
            {creating === "prompt" ? m("한국어 이름 · 비우면 지시문 첫 줄", "Name · blank uses the first line of the prompt") : m("한국어 이름", "Name")}
          </label>
          <input
            id={nameId}
            className={field}
            name="name"
            defaultValue={initial.name}
            required={creating === "watch" || creating === "script"}
            aria-describedby={creating === "watch" ? `${id}-name-hint` : undefined}
          />
          {creating === "watch" && <span id={`${id}-name-hint`} className="text-xs text-[var(--fg-muted)]">{watchNameHint}</span>}
        </div>
        <div>
          <label htmlFor={descriptionId} className="block">
            {creating === "prompt" ? m("언제 무엇을 해 주나요? · 비워도 돼요", "What happens and when? · optional") : m("언제 무엇을 해 주나요?", "What happens and when?")}
          </label>
          <textarea
            id={descriptionId}
            rows={3}
            className={field + " py-2"}
            name="description"
            defaultValue={initial.description}
            required={creating === "watch" || creating === "script"}
            placeholder={m("매일 아침 9시에 새 용어 세 개와 뜻을 기록해요.", "Every morning at 9, record three new terms and their meanings.")}
            aria-describedby={hasScriptDescription ? descriptionHintId : undefined}
          />
        </div>
        {hasScriptDescription && (
          <p id={descriptionHintId} className="m-0 text-xs text-[var(--fg-muted)] [overflow-wrap:anywhere]">
            {m("설명을 비우면 표시할 문구", "Default when empty")} · {routine?.script_description}
          </p>
        )}
        {creating === "watch" && <>
          {choice("target", m("무엇을 지켜볼까요?", "What should it watch?"), target, [
            ["web", m("웹 페이지", "Web page")], ["mail", m("메일", "Mail")], ["build", m("빌드", "Build")],
          ], value => setTarget(value as Target))}
          {choice("frequency", m("몇 번 알릴까요?", "How often should it tell you?"), once ? "once" : "repeat", [
            ["repeat", m("바뀔 때마다", "Every time")], ["once", m("한 번만", "Just once")],
          ], value => setOnce(value === "once"))}
          {target === "web" && <>
            {input("url", m("웹 주소", "Web address"), { type: "url", placeholder: "https://example.com/notice" })}
            {choice("expect", m("언제 알릴까요?", "When should it tell you?"), expect, [
              ["changed", m("내용이 바뀌면", "The content changes")],
              ["contains", m("글자가 보이면", "Text appears")],
              ["status", m("응답 번호가 맞으면", "The status code matches")],
            ], setExpect)}
            {expect === "contains" && input("contains", m("찾을 글자", "Text to find"))}
            {expect === "status" && input("status", m("응답 번호", "Status code"), { type: "number", min: 100, max: 599, placeholder: "200" })}
          </>}
          {target === "mail" && <>
            {input("from_contains", m("보낸 사람에 들어갈 글자", "Sender contains"))}
            {input("subject_contains", m("제목에 들어갈 글자", "Subject contains"))}
          </>}
          {target === "build" && <>
            {input("repo", m("저장소", "Repository"), { placeholder: "owner/project" })}
            {once ? input("run_id", m("실행 번호", "Run ID"), { type: "number", min: 1 }) : <>
              {input("workflow", m("워크플로", "Workflow"), { placeholder: "ci.yml" })}
              {input("branch", m("가지 · 비우면 모두", "Branch · blank watches all"), { required: false, placeholder: "main" })}
              <label className="flex min-h-11 items-center gap-2">
                <input type="checkbox" name="failures_only" />{m("실패만 알리기", "Only tell me about failures")}
              </label>
            </>}
          </>}
        </>}
        {creating === "script" && <>
          <div>
            <label htmlFor={scriptRefId} className="block">{m("스크립트 경로", "Script reference")}</label>
            <input
              id={scriptRefId}
              className={field}
              name="script_ref"
              placeholder="terms.js"
              required
              aria-describedby={scriptRefHintId}
            />
          </div>
          <p id={scriptRefHintId} className="m-0 text-xs text-[var(--fg-muted)]">
            {watchNameHint}
          </p>
        </>}
        <div>
          <label htmlFor={executionModeId} className="block">{m("실행 방식", "Run mode")}</label>
          <select
            id={executionModeId}
            className={field}
            name="execution_mode"
            value={mode}
            onChange={e => setMode(e.target.value)}
            aria-describedby={routine ? executionModeHintId : undefined}
          >
            {!initial.execution_mode && <option value="">{m("지금 방식은 더 쓸 수 없어요. 새로 골라 주세요", "Retired mode. Choose a new one")}</option>}
            {(routine || kind === "script") && <option value="script">{m("스크립트만 실행", "Script only")}</option>}
            <option value="thread">{m("스레드에 보내기", "Thread")}</option>
            <option value="channel">{m("채널에 보내기", "Channel")}</option>
          </select>
          {routine && <span id={executionModeHintId} className="text-xs text-[var(--fg-muted)]">{m("바꾸면 다음 실행부터 적용돼요.", "Applies from the next run.")}</span>}
        </div>
        {mode !== "script" && <div>
          <label htmlFor={`${id}-ai`} className="block">{m("답할 AI", "AI")}</label>
          <select id={`${id}-ai`} className={field} name="provider" value={ai} onChange={e => setAi(e.target.value)}>
            <option value="">{m("채널 설정대로", "Same as the channel")}</option>
            <option value="auto">{m("오토 · 실행할 때마다 고르기", "Auto · choose each run")}</option>
            {Object.entries(AI_NAMES).map(([value, name]) => <option key={value} value={value}>{name}</option>)}
          </select>
        </div>}
        {mode !== "script" && ai !== "" && ai !== "auto" && <div key={ai}>
          <label htmlFor={`${id}-model`} className="block">{m("모델 · 비우면 채널 설정대로", "Model · blank uses the channel setting")}</label>
          <input id={`${id}-model`} className={field} name="model" defaultValue={ai === savedAi.provider ? savedAi.model ?? "" : ""} />
        </div>}
        <div>
          <label htmlFor={agentId} className="block">{m("담당", "Agent")}</label>
          <select
            id={agentId}
            className={field}
            name="agent_id"
            value={agent}
            onChange={e => setAgent(e.target.value)}
            required={creating === "prompt" || creating === "watch"}
            aria-describedby={routine ? nextRunHintId : undefined}
          >
            {!initial.agent_id && <option value="">{!routine && needsSchedule ? m("담당을 골라 주세요", "Choose an agent") : m("지정하지 않음", "Unassigned")}</option>}
            {initial.agent_id && !agents?.some(({ id }) => id === initial.agent_id) && <option value={initial.agent_id}>{initial.agent_id}</option>}
            {agents?.map(agent => <option key={agent.id} value={agent.id}>{localeName(language, agent)}</option>)}
          </select>
        </div>
        {creating === "prompt" && choice("frequency", m("언제 실행할까요?", "When should it run?"), once ? "once" : "repeat", [
          ["repeat", m("되풀이", "Repeat")], ["once", m("한 번만", "Just once")],
        ], value => setOnce(value === "once"))}
        {creating === "prompt" && once ? input("next_due_at", m("날짜와 시각 · 이 기기의 시간대", "Date and time · this device's time zone"), { type: "datetime-local" }) : <div>
          <label htmlFor={scheduleId} className="block">
            {needsSchedule ? m("예약식", "Schedule") : m("예약식 · 비우면 수동 실행", "Schedule · leave blank for manual runs")}
          </label>
          <input
            id={scheduleId}
            className={field}
            name="schedule"
            placeholder="0 9 * * *"
            value={schedule}
            onChange={e => setSchedule(e.target.value)}
            required={creating === "prompt" || creating === "watch"}
            aria-describedby={routine ? `${scheduleHintId} ${nextRunHintId}` : scheduleHintId}
          />
          <span id={scheduleHintId} aria-live="polite" className="text-xs text-[var(--fg-muted)]">{scheduleHint}</span>
        </div>}
        {routine && <p id={nextRunHintId} className="m-0 text-xs text-[var(--fg-muted)]">{m("바꾸면 다음 실행부터 적용돼요.", "Applies from the next run.")}</p>}
        <label htmlFor={isTestId} className="flex min-h-11 items-center gap-2">
          <input id={isTestId} type="checkbox" name="is_test" defaultChecked={initial.is_test} />{m("시험용 루틴", "Test routine")}
        </label>
        {error && <p role="alert" className="m-0 text-[var(--err)]">{error}</p>}
        <div className="flex gap-2">
          <Button type="submit" loading={saving}>{m("저장", "Save")}</Button>
          <Button variant="secondary" onClick={onCancel}>{m("취소", "Cancel")}</Button>
        </div>
      </fieldset>
    </form>
  );
}
