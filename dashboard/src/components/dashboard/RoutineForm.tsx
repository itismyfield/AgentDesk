import { useState, type FormEvent } from "react";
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
  const agents = useWorkspaceAgents();
  const [initial] = useState(() => ({
    name: routine ? storedRoutineName(routine) : "",
    description: routine?.description ?? "",
    is_test: routine?.is_test ?? false,
    execution_mode: routine ? routine.effective_execution_mode ?? "" : "script",
  }));
  const [schedule, setSchedule] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  const save = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (saving) return;
    const data = new FormData(event.currentTarget);
    const text = (key: string) => String(data.get(key) ?? "").trim();
    const name = text("name"), description = text("description"), is_test = data.has("is_test"), execution_mode = text("execution_mode");
    if ((!routine || name !== initial.name) && !/[가-힣]/.test(name)) {
      setError(m("이름을 한국어로 입력해 주세요.", "Enter a Korean name."));
      return;
    }
    const checkDescription = !routine || (description !== "" && description !== initial.description);
    if (checkDescription && (!/[가-힣]/.test(description) || /[\r\n\u2028\u2029]/.test(description))) {
      setError(m("언제 무엇을 해 주는지 한국어 한 줄로 입력해 주세요.", "Describe what happens and when in Korean."));
      return;
    }
    setSaving(true);
    setError("");
    try {
      if (routine) {
        const changes: Partial<RoutineEditFields> = {};
        if (name !== initial.name) changes.name = name;
        if (description !== initial.description) changes.description = description || null;
        if (is_test !== initial.is_test) changes.is_test = is_test;
        if (execution_mode && execution_mode !== initial.execution_mode) changes.execution_mode = execution_mode;
        if (!Object.keys(changes).length) return onCancel();
        onSaved(await editRoutine(routine.id, changes));
      } else {
        onSaved(await createRoutine({
          name, description, is_test, script_ref: text("script_ref"), schedule: schedule.trim() || null,
          execution_mode, agent_id: text("agent_id") || null,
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
        <label>{m("한국어 이름", "Korean name")}
          <input className={field} name="name" defaultValue={initial.name} required={!routine} />
        </label>
        <label>{m("언제 무엇을 해 주나요?", "What happens and when? (Korean)")}
          <textarea rows={3} className={field + " py-2"} name="description" defaultValue={initial.description} required={!routine} placeholder="매일 아침 9시에 새 용어 세 개와 뜻을 기록해요." />
        </label>
        {routine?.script_description && <p className="m-0 text-xs text-[var(--fg-muted)] [overflow-wrap:anywhere]">{m("설명을 비우면 표시할 문구", "Default when empty")} · {routine.script_description}</p>}
        {!routine && <>
          <label>{m("스크립트 경로", "Script reference")}
            <input className={field} name="script_ref" placeholder="terms.js" required />
          </label>
          <p className="m-0 text-xs text-[var(--fg-muted)]">{m("내장 감시는 처음 등록한 이름을 지시문으로 사용해요.", "Built-in checks use the initial name as their instruction.")}</p>
        </>}
        <label>{m("실행 방식", "Run mode")}
          <select className={field} name="execution_mode" defaultValue={initial.execution_mode}>
            {!initial.execution_mode && <option value="">{m("지금 방식은 더 쓸 수 없어요. 새로 골라 주세요", "Retired mode. Choose a new one")}</option>}
            <option value="script">{m("스크립트만 실행", "Script only")}</option>
            <option value="thread">{m("스레드에 보내기", "Thread")}</option>
            <option value="channel">{m("채널에 보내기", "Channel")}</option>
          </select>
          {routine && <span className="text-xs text-[var(--fg-muted)]">{m("바꾸면 다음 실행부터 적용돼요.", "Applies from the next run.")}</span>}
        </label>
        {!routine && <>
          <label>{m("담당", "Agent")}
            <select className={field} name="agent_id">
              <option value="">{m("지정하지 않음", "Unassigned")}</option>
              {agents?.map(agent => <option key={agent.id} value={agent.id}>{localeName(language, agent)}</option>)}
            </select>
          </label>
          <label>{m("예약식 · 비우면 수동 실행", "Schedule · leave blank for manual runs")}
            <input className={field} name="schedule" placeholder="0 9 * * *" value={schedule} onChange={e => setSchedule(e.target.value)} />
            <span aria-live="polite" className="text-xs text-[var(--fg-muted)]">{describeRoutineSchedule(schedule, language)}</span>
          </label>
        </>}
        <label className="flex min-h-11 items-center gap-2">
          <input type="checkbox" name="is_test" defaultChecked={initial.is_test} />{m("시험용 루틴", "Test routine")}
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
