import { useQueryClient } from "@tanstack/react-query";
import { Plus } from "lucide-react";
import { useRef, useState, type ChangeEvent, type FormEvent } from "react";
import { useNavigate } from "react-router";
import { ApiRequestError, request } from "../../api/httpClient";
import type { Project } from "../../api/projects";
import { Button } from "../../kit/free/button-clean";
import { Select } from "../../kit/free/select-clean";
import { TextArea } from "../../kit/free/text-area-clean";
import { TextField } from "../../kit/free/text-field-clean";
import { Cap, KitCard } from "../common/KitPrimitives";
import { projectKey, projectListKey, useWorkspaces } from "./projectQueries";
import { projectPath, type Tr } from "./projectView";
import { useProjectScope, type WorkspaceEntry } from "./workspaces";

export default function ProjectCreate({ tr }: { tr: Tr }) {
  const scope = useProjectScope();
  return scope ? <Draft key={scope.workspace.id} workspace={scope.workspace} projects={scope.projects} tr={tr} /> : null;
}

const blank = { name: "", id: "", repo: "", umbrella_issue: "", description: "", pipeline: "" };

function refusal(reason: unknown, tr: Tr) {
  if (!(reason instanceof ApiRequestError)) return tr("저장하지 못했어요. 다시 시도해 주세요.", "Could not save. Please try again.");
  const body = reason.body as { context?: { problems?: { at: string; detail: string }[] } } | undefined;
  const problem = body?.context?.problems?.[0];
  return [reason.message, problem?.at, problem?.detail].filter(Boolean).join(" · ");
}

function Draft({ workspace, projects, tr }: { workspace: WorkspaceEntry; projects: Project[]; tr: Tr }) {
  const spaces = useWorkspaces().data;
  const client = useQueryClient();
  const navigate = useNavigate();
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState(blank);
  const [source, setSource] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const sending = useRef(false);
  const missing = source !== "" && !projects.some(({ id }) => id === source);
  const title = tr("새 프로젝트", "New project");

  if (!spaces) return null;
  if (!spaces.some((entry) => entry.id === workspace.id && entry.decision_agent)) {
    return <Cap>{tr("등록된 워크스페이스에서 프로젝트를 만들 수 있어요.", "Choose a registered workspace to create a project.")}</Cap>;
  }
  if (!open) return (
    <div className="flex justify-end">
      <Button icon={<Plus aria-hidden />} onClick={() => setOpen(true)}>{title}</Button>
    </div>
  );

  const field = (name: keyof typeof blank) => ({
    name, value: draft[name], disabled: busy,
    onChange: (event: ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => {
      const value = event.target.value;
      setDraft((previous) => ({ ...previous, [name]: value }));
    },
  });

  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (sending.current || missing) return;
    const project = {
      workspace_id: workspace.id, status: "planned", name: draft.name.trim(), id: draft.id.trim(),
      repo: draft.repo.trim() || null, umbrella_issue: draft.umbrella_issue ? Number(draft.umbrella_issue) : null,
      description: draft.description.trim(),
    };
    let definition: { pipeline_from: string } | { pipeline: unknown };
    try {
      definition = source ? { pipeline_from: source } : { pipeline: JSON.parse(draft.pipeline) };
    } catch {
      setError(tr("파이프라인 정의의 JSON 형식을 확인해 주세요.", "Check the JSON in the pipeline definition."));
      return;
    }
    sending.current = true;
    setBusy(true);
    setError("");
    try {
      const { project: saved } = await request("/api/projects", {
        method: "POST", body: JSON.stringify({ project, ...definition }), suppressErrorToast: true,
      }, "ProjectResponse");
      client.setQueryData(projectKey(saved.id), saved);
      void client.invalidateQueries({ queryKey: projectListKey });
      void navigate(projectPath(saved.id));
    } catch (reason) {
      setError(refusal(reason, tr));
      sending.current = false;
      setBusy(false);
    }
  };

  return (
    <KitCard pad="md" className="min-w-0">
      <form aria-label={title} onSubmit={submit} className="grid min-w-0 grid-cols-1 gap-3">
        <div>
          <h2 className="m-0 text-sm font-semibold">{title} · {workspace.name}</h2>
          <Cap>{tr("준비됨 상태로 저장해요. 작업을 시작하거나 배정하지 않아요.", "Saved as planned. No tasks will start or be assigned.")}</Cap>
        </div>
        <div className="grid min-w-0 grid-cols-1 gap-3 sm:grid-cols-2">
          <TextField {...field("name")} label={tr("이름", "Name")} required autoFocus />
          <TextField {...field("id")} label={tr("식별자", "Project ID")} required maxLength={64} autoCapitalize="none"
            pattern="[a-z0-9_\-]+" hint={tr("영문 소문자, 숫자, -, _ 64자 이내", "Up to 64 lowercase letters, digits, - or _")} />
          <TextField {...field("repo")} label={tr("저장소", "Repository")} placeholder="owner/repo" required={!!draft.umbrella_issue} autoCapitalize="none" />
          <TextField {...field("umbrella_issue")} label={tr("엄브렐라 이슈 번호 (선택)", "Umbrella issue number (optional)")}
            type="number" min={1} max={Number.MAX_SAFE_INTEGER} inputMode="numeric" />
        </div>
        <TextArea {...field("description")} label={tr("목표", "Goal")} minRows={2} />
        {projects.length > 0 || missing ? (
          <Select
            label={tr("파이프라인 정의", "Pipeline definition")} value={source} disabled={busy} onChange={setSource}
            options={[
              { value: "", label: tr("직접 입력", "Enter JSON") },
              ...projects.map(({ id, name }) => ({ value: id, label: name, description: id })),
            ]}
            placeholder={tr("정의 선택", "Choose a definition")}
            error={missing ? tr("원본이 목록에서 사라졌어요. 정의를 다시 선택해 주세요.", "Source no longer listed. Choose a definition again.") : undefined}
            hint={tr("정의만 복사해요. 기존 작업과 실행 기록은 가져오지 않아요.", "Only the definition is copied. Tasks and run history stay behind.")}
          />
        ) : null}
        {!source ? (
          <TextArea {...field("pipeline")} label={tr("파이프라인 정의 (JSON)", "Pipeline definition (JSON)")} required spellCheck={false} inputClassName="font-mono"
            hint={tr("pipeline 이름과 stages가 있는 정의를 붙여 넣으세요.", "Paste a definition with a pipeline name and stages.")} />
        ) : null}
        {error ? <p role="alert" className="m-0 text-[13px] text-[var(--err-fg)]">{error}</p> : null}
        <div className="flex flex-wrap gap-2">
          <Button type="submit" loading={busy} disabled={busy || missing || !draft.name.trim() || !draft.id.trim()}>{tr("초안 저장", "Save draft")}</Button>
          <Button variant="secondary" disabled={busy} onClick={() => setOpen(false)}>{tr("접기", "Collapse")}</Button>
        </div>
      </form>
    </KitCard>
  );
}
