import { useId, useState, type FormEvent } from "react";
import { createRoutine, editRoutine, type RoutineDisplayRecord, type RoutineEditFields, type RoutineRecord } from "../../api/routines";
import { useWorkspaceAgents } from "../../contexts/WorkspaceContext";
import { localeName } from "../../i18n";
import { Button } from "../../kit/free/button-clean";
import type { TFunction } from "./model";
import type { RoutineLanguage } from "./routineBoard";
import { describeRoutineSchedule, routineEditRefusal, storedRoutineName } from "./routineModel";

interface Props {
  routine?: RoutineRecord;
  language: RoutineLanguage;
  t: TFunction;
  onCancel: () => void;
  onSaved: (saved: RoutineDisplayRecord) => void;
}

const field = "mt-1 block min-h-11 w-full min-w-0 rounded-[var(--r-sm)] border border-[var(--line)] bg-[var(--bg-1)] px-3 text-sm text-[var(--fg)]";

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
  const isTestId = `${id}-is-test`;
  const hasScriptDescription = Boolean(routine?.script_description && fitsLanguage(routine.script_description));
  const agents = useWorkspaceAgents();
  const [initial] = useState(() => ({
    name: routine ? storedRoutineName(routine) : "",
    description: routine?.description ?? "",
    is_test: routine?.is_test ?? false,
    execution_mode: routine ? routine.effective_execution_mode ?? "" : "script",
  }));
  const [schedule, setSchedule] = useState("");
  const [ai, setAi] = useState(routine?.provider ?? "");
  const savedAi = { provider: routine?.provider ?? null, model: routine?.model ?? null, difficulty: routine?.difficulty ?? null };
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (saving) return;
    const data = new FormData(event.currentTarget);
    const text = (key: string) => String(data.get(key) ?? "").trim();
    const name = text("name"), description = text("description"), is_test = data.has("is_test"), execution_mode = text("execution_mode");
    if ((!routine || name !== initial.name) && (!name || !fitsLanguage(name))) {
      setError(m("이름을 한국어로 입력해 주세요.", "Enter a name."));
      return;
    }
    const checkDescription = !routine || (description !== "" && description !== initial.description);
    if (checkDescription && (!description || !fitsLanguage(description) || /[\r\n\u2028\u2029]/.test(description))) {
      setError(m("언제 무엇을 해 주는지 한국어 한 줄로 입력해 주세요.", "Describe what happens and when in one line."));
      return;
    }
    const chosenAi = {
      provider: ai || null,
      model: ai && ai !== "auto" ? text("model") || null : null,
      difficulty: ai === "auto" ? text("difficulty") || null : null,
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
        if (chosenAi.provider !== savedAi.provider || chosenAi.model !== savedAi.model || chosenAi.difficulty !== savedAi.difficulty) Object.assign(changes, chosenAi);
        if (!Object.keys(changes).length) return onCancel();
        onSaved(await editRoutine(routine.id, changes));
      } else {
        onSaved(await createRoutine({
          name, description, is_test, script_ref: text("script_ref"), schedule: schedule.trim() || null,
          execution_mode, agent_id: text("agent_id") || null, ...(ai ? chosenAi : {}),
        }));
      }
    } catch (cause) {
      setError(routineEditRefusal(cause, t) ?? m("저장하지 못했어요. 입력한 내용을 확인하고 다시 시도해 주세요.", "Could not save. Check the fields and try again."));
    } finally {
      setSaving(false);
    }
  };

  return (
    <form onSubmit={save} className="min-w-0 text-sm text-[var(--fg)]">
      <fieldset disabled={saving} className="m-0 flex min-w-0 flex-col gap-4 border-0 p-0">
        <div>
          <label htmlFor={nameId} className="block">{m("한국어 이름", "Name")}</label>
          <input id={nameId} className={field} name="name" defaultValue={initial.name} required={!routine} />
        </div>
        <div>
          <label htmlFor={descriptionId} className="block">{m("언제 무엇을 해 주나요?", "What happens and when?")}</label>
          <textarea
            id={descriptionId}
            rows={3}
            className={field + " py-2"}
            name="description"
            defaultValue={initial.description}
            required={!routine}
            placeholder={m("매일 아침 9시에 새 용어 세 개와 뜻을 기록해요.", "Every morning at 9, record three new terms and their meanings.")}
            aria-describedby={hasScriptDescription ? descriptionHintId : undefined}
          />
        </div>
        {hasScriptDescription && (
          <p id={descriptionHintId} className="m-0 text-xs text-[var(--fg-muted)] [overflow-wrap:anywhere]">
            {m("설명을 비우면 표시할 문구", "Default when empty")} · {routine?.script_description}
          </p>
        )}
        {!routine && <>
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
            {m("내장 감시는 처음 등록한 이름을 지시문으로 사용해요.", "Built-in checks use the initial name as their instruction.")}
          </p>
        </>}
        <div>
          <label htmlFor={executionModeId} className="block">{m("실행 방식", "Run mode")}</label>
          <select
            id={executionModeId}
            className={field}
            name="execution_mode"
            defaultValue={initial.execution_mode}
            aria-describedby={routine ? executionModeHintId : undefined}
          >
            {!initial.execution_mode && <option value="">{m("지금 방식은 더 쓸 수 없어요. 새로 골라 주세요", "Retired mode. Choose a new one")}</option>}
            <option value="script">{m("스크립트만 실행", "Script only")}</option>
            <option value="thread">{m("스레드에 보내기", "Thread")}</option>
            <option value="channel">{m("채널에 보내기", "Channel")}</option>
          </select>
          {routine && <span id={executionModeHintId} className="text-xs text-[var(--fg-muted)]">{m("바꾸면 다음 실행부터 적용돼요.", "Applies from the next run.")}</span>}
        </div>
        <div>
          <label htmlFor={`${id}-ai`} className="block">{m("답할 AI", "AI")}</label>
          <select id={`${id}-ai`} className={field} name="provider" value={ai} onChange={e => setAi(e.target.value)}>
            <option value="">{m("채널 설정대로", "Same as the channel")}</option>
            <option value="auto">{m("오토 · 실행할 때마다 고르기", "Auto · choose each run")}</option>
            <option value="claude">Claude</option>
            <option value="codex">Codex</option>
            <option value="antigravity">Antigravity</option>
          </select>
        </div>
        {ai === "auto" && <div>
          <label htmlFor={`${id}-difficulty`} className="block">{m("일의 난이도", "Difficulty")}</label>
          <select id={`${id}-difficulty`} className={field} name="difficulty" defaultValue={savedAi.difficulty ?? ""}>
            <option value="">{m("정하지 않음", "Not set")}</option>
            <option value="하">{m("쉬움", "Easy")}</option>
            <option value="중">{m("보통", "Normal")}</option>
            <option value="상">{m("어려움", "Hard")}</option>
            <option value="극상">{m("아주 어려움", "Very hard")}</option>
          </select>
        </div>}
        {ai !== "" && ai !== "auto" && <div key={ai}>
          <label htmlFor={`${id}-model`} className="block">{m("모델 · 비우면 채널 설정대로", "Model · blank uses the channel setting")}</label>
          <input id={`${id}-model`} className={field} name="model" defaultValue={ai === savedAi.provider ? savedAi.model ?? "" : ""} />
        </div>}
        {!routine && <>
          <div>
            <label htmlFor={agentId} className="block">{m("담당", "Agent")}</label>
            <select id={agentId} className={field} name="agent_id">
              <option value="">{m("지정하지 않음", "Unassigned")}</option>
              {agents?.map(agent => <option key={agent.id} value={agent.id}>{localeName(language, agent)}</option>)}
            </select>
          </div>
          <div>
            <label htmlFor={scheduleId} className="block">{m("예약식 · 비우면 수동 실행", "Schedule · leave blank for manual runs")}</label>
            <input
              id={scheduleId}
              className={field}
              name="schedule"
              placeholder="0 9 * * *"
              value={schedule}
              onChange={e => setSchedule(e.target.value)}
              aria-describedby={scheduleHintId}
            />
            <span id={scheduleHintId} aria-live="polite" className="text-xs text-[var(--fg-muted)]">{describeRoutineSchedule(schedule, language)}</span>
          </div>
        </>}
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
