import { useState } from "react";
import type { ItemFields, Project, ProjectChange, ProjectItemDetail, TaskState } from "../../api/projects";
import { Button } from "../../kit/free/button-clean";
import { useProjectItem } from "./projectQueries";
import { taskLabel, type Tr } from "./projectView";

interface Props {
  project: Project;
  task?: TaskState;
  tr: Tr;
  locked: boolean;
  busy: boolean;
  run: (change: ProjectChange) => void;
}

export function ExistingItem(props: Props & { task: TaskState }) {
  const { task, project, tr } = props;
  const read = useProjectItem(project.id, task.id);
  const item = read.data;
  const stale = !item || read.isError || read.isStale || item.revision !== task.revision || item.project_id !== project.id || item.id !== task.id;
  return <>
    {stale && !read.isFetching && <Button variant="ghost" onClick={() => void read.refetch()}>{tr("작업 다시 읽기", "Refresh task")}</Button>}
    {item && <ProjectItemForm {...props} item={item} locked={props.locked || stale || read.isFetching} />}
  </>;
}

function values(project: Project, item?: ProjectItemDetail) {
  return {
    id: item?.id ?? "", title: item?.title ?? "", repo: item?.repo ?? project.repo ?? "",
    issue_number: String(item?.issue_number ?? ""), priority: item?.priority ?? "",
    acceptance: item?.acceptance.map((rule) => rule.text).join("\n") ?? "",
    depends_on: item?.depends_on.join(", ") ?? "",
  };
}

type Values = ReturnType<typeof values>;
type Field = keyof Values;
export const inputClass = "min-h-9 min-w-0 rounded-[var(--r-sm)] border border-[var(--line)] bg-[var(--bg)] px-2 py-1 text-[13px] text-[var(--fg)] disabled:opacity-60";

export function ProjectItemForm({ project, item, task, locked, busy, run, tr }: Props & { item?: ProjectItemDetail }) {
  const [draft, setDraft] = useState<{ revision?: number; base: Values; fields: Partial<Values> }>();
  const now = values(project, item);
  const base = draft?.base ?? now;
  const data = { ...base, ...draft?.fields };
  const changed = draft && (draft.revision !== item?.revision || JSON.stringify(base) !== JSON.stringify(now));
  const controls = project.controls!;
  const pinned = item?.pipeline_revision_id != null || !!item?.pinned_spec;
  const dependenciesLocked = pinned ? !!controls.graph_denied : controls.unknown > 0 || controls.external > 0;
  const block = locked || Boolean(controls.edit_denied);
  const readOnly = (key: Field) => !!controls.edit_denied || (key === "id" && !!item) || (key === "depends_on" && dependenciesLocked)
    || (pinned && (key === "repo" || key === "acceptance"));
  const names = {
    id: tr("작업 ID", "Task ID"), title: tr("제목", "Title"), repo: tr("저장소", "Repository"), issue_number: tr("요구 이슈 번호", "Issue number"),
    priority: tr("우선순위", "Priority"), depends_on: tr("선행 ID (쉼표 구분)", "Dependencies (comma separated)"), acceptance: tr("완료 기준 (한 줄에 하나)", "Acceptance criteria (one per line)"),
  };
  const needs = data.depends_on.trim() ? data.depends_on.split(",").map((id) => id.trim()).sort() : [];
  const rules = data.acceptance.split("\n").map((line) => line.trim());
  const issue = Number(data.issue_number);
  const edits = (key: Field) => !item || data[key] !== base[key];
  const invalid = !/^[a-z0-9_-]{1,64}$/.test(data.id) ? tr("ID는 소문자, 숫자, -, _ 1~64자입니다.", "Use 1–64 lowercase letters, digits, - or _.")
    : !item && controls.tasks.some((t) => t.id === data.id) ? tr("이미 쓰는 ID입니다.", "Duplicate ID.")
    : !data.title.trim() || (edits("priority") && !data.priority) || (edits("issue_number") || edits("repo")) && (!data.repo.trim() || !/^\d+$/.test(data.issue_number) || !Number.isSafeInteger(issue) || issue < 1) ? tr("제목, 저장소, 이슈 번호와 우선순위를 입력하세요.", "Enter a title, repository, positive issue number and priority.")
    : !pinned && edits("acceptance") && rules.some((line) => !line) ? tr("비어 있는 완료 기준이 있습니다.", "Each criterion needs text.")
    : new Set(needs).size !== needs.length ? tr("중복된 선행입니다.", "Duplicate dependency.")
    : needs.some((id) => !id || !controls.tasks.some((t) => t.id === id)) ? tr("선행 ID를 확인하세요.", "Unknown dependency.")
    : null;
  const fields: Partial<ItemFields> = {};
  if (edits("title")) fields.title = data.title.trim();
  if (!pinned && edits("repo")) fields.repo = data.repo.trim();
  if (edits("issue_number")) fields.issue_number = issue;
  if (edits("priority")) fields.priority = data.priority as ItemFields["priority"];
  if (edits("depends_on")) fields.depends_on = needs;
  if (!pinned && edits("acceptance")) {
    const ids = new Set(item?.acceptance.map((r) => r.id));
    let n = 1;
    fields.acceptance = rules.map((text, index) => {
      while (ids.has("criterion-" + n)) n++;
      return { id: item?.acceptance[index]?.id ?? "criterion-" + n++, text };
    });
  }
  const disabled = block || !!invalid || busy || changed || !Object.keys(fields).length || (dependenciesLocked && !!fields.depends_on && (!!item || !!needs.length));
  const followers = controls.tasks.filter((t) => t.depends_on.includes(task?.id ?? ""));
  return (
    <form className="grid gap-2 rounded-[var(--r-md)] border border-[var(--line-soft)] bg-[var(--bg-2)] p-3" onSubmit={(e) => {
      e.preventDefault();
      if (!disabled) run({ kind: item ? "edit" : "create", id: data.id, revision: item?.revision, fields });
    }}>
      {task && <div className="grid gap-1">
        <strong>{task.id} · {taskLabel(task, tr)} · r{task.revision} {task.waiting}</strong>
        <span>{tr("직접 후속", "Direct successors")} · {followers.map((t) => t.id).join(", ") || "—"}</span>
        <span>{tr("해제 시 준비", "Ready on release")} · {followers.filter((t) => t.ready_after === task.id).map((t) => t.id).join(", ") || "—"}</span>
      </div>}
      <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
        {(Object.keys(names) as Field[]).map((key) => {
          const props = {
            name: key, value: data[key], className: inputClass, disabled: readOnly(key) || (key === "priority" && (locked || busy)),
            onChange: (e: { target: { value: string } }) => setDraft({ base, revision: draft?.revision ?? item?.revision, fields: { ...draft?.fields, [key]: e.target.value } }),
          };
          return <label key={key} className={`grid min-w-0 content-start gap-1 ${key === "acceptance" ? "col-span-full" : ""}`}>
            {names[key]}
            {key === "acceptance" ? <textarea {...props} readOnly={locked || busy} rows={2} /> : key === "priority"
              ? <select {...props}>{["", "0", "0'", "1", "2"].map((p) => <option key={p} value={p}>{p || "—"}</option>)}</select>
              : <input {...props} readOnly={locked || busy} inputMode={key === "issue_number" ? "numeric" : "text"} />}
            {changed && base[key] !== now[key] && <span className="whitespace-pre-wrap text-[var(--warn-fg)]">{tr("서버 값", "Server value")} · {now[key] || "—"}</span>}
          </label>;
        })}
      </div>
      {!controls.edit_denied && dependenciesLocked && <span>{tr("진행 중인 실행이 끝나야 선행을 변경할 수 있어요.", "Dependencies are locked until active runs settle.")}</span>}
      {pinned && <span>{tr("실행에 고정한 기준", "Pinned criteria")} · {item?.pinned_spec?.acceptance.map((r) => r.text).join(" · ")}</span>}
      {draft && invalid && <span role="alert">{invalid}</span>}
      <div className="flex flex-wrap gap-2">
        <Button size="sm" type="submit" disabled={disabled}>{tr("작업 저장", "Save task")}</Button>
        {changed && <Button variant="secondary" disabled={busy} onClick={() => setDraft({ ...draft, base: now, revision: item?.revision })}>{tr("새 버전에 내 변경 적용", "Rebase draft")}</Button>}
        {draft && <Button variant="ghost" disabled={busy} onClick={() => setDraft(undefined)}>{tr("초안 버리기", "Discard draft")}</Button>}
        {task?.status === "failed" && <Button disabled={block || busy || !task.retryable} onClick={() => run({ kind: "reopen", task })}>{tr("재시도 준비", "Prepare retry")}</Button>}
        {task && task.status !== "done" && task.status !== "cancelled" && <Button variant="destructive" disabled={block || busy || !!changed} onClick={() => run({ kind: "cancel", task })}>{tr("작업 취소", "Cancel task")}</Button>}
      </div>
    </form>
  );
}
