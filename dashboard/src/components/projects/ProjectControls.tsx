import { useState } from "react";
import type { Project } from "../../api/projects";
import { Button } from "../../kit/free/button-clean";
import { plainLine } from "../../lib/plainLine";
import { seoulTime } from "../../lib/seoulTime";
import { AgentDetailSection } from "../agent-manager/AgentInfoCardSections";
import { ExistingItem, inputClass, ProjectItemForm } from "./ProjectItemForm";
import { itemState, projectPath, projectState, type Tr } from "./projectView";
import { useProjectChange } from "./useProjectChange";

const BESIDE_TITLE_ON_PHONE = "max-[899px]:contents max-[899px]:[&>h3]:col-start-2 max-[899px]:[&>h3]:row-start-1 max-[899px]:[&>div]:col-span-full max-[899px]:[&>div]:row-start-2";

export default function ProjectControls({ project, tr, connected, online, locked, observed }: {
  project: Project; tr: Tr; connected: boolean; online: boolean; locked: boolean; observed: number;
}) {
  const [selection, select] = useState("");
  const facts = project.controls!;
  const [open, setOpen] = useState(project.status !== "active" || project.control !== "running" || facts.unknown > 0);
  const { id } = project;
  const task = facts.tasks.find((t) => t.id === selection);
  const { run, busy, message, show, refresh, dialog } = useProjectChange({
    project,
    itemId: selection && selection !== "+" ? selection : undefined,
    online,
    locked,
    tr,
    onAccepted: (change) => {
      if ("fields" in change) select("");
    },
  });
  const props = { project, tr, locked, busy, run };
  const copy = async () => {
    const link = new URL(projectPath(id, task?.id), location.origin);
    const label = (task ? itemState(task, tr) : projectState(project, tr)).text;
    try {
      await navigator.clipboard.writeText([link.href, new Date(observed).toISOString(), "r" + (task ?? project).revision, "#" + facts.event_seq, label].join(" · "));
      show(tr("상태를 복사했어요.", "Status copied."));
    } catch { show(tr("복사할 수 없어요.", "Could not copy.")); }
  };
  return <>
    <AgentDetailSection title={tr("프로젝트 제어", "Project controls")} className={BESIDE_TITLE_ON_PHONE} fold={{ foldable: true, open, keepMounted: true, onToggle: () => setOpen(!open) }}>
      <div className="grid min-w-0 grid-cols-1 gap-2 text-[13px] [overflow-wrap:anywhere]">
        <div className="flex flex-wrap items-center gap-2">
          <select className={inputClass + " w-full sm:w-72"} aria-label={tr("일감 편집", "Edit item")} name="task" value={selection} disabled={busy} onChange={(e) => { select(e.target.value); show(""); }}>
            <option value="">{tr("일감 선택", "Select item")}</option>
            {selection === "+" && <option value="+">{tr("새 일감", "New item")}</option>}
            {facts.tasks.map((t) => <option key={t.id} value={t.id}>{[t.number && `#${t.number}`, plainLine(t.title), itemState(t, tr).text].filter(Boolean).join(" · ")}</option>)}
          </select>
          <Button size="sm" variant="secondary" disabled={locked || busy || !!facts.edit_denied} onClick={() => { select("+"); show(""); }}>{tr("일감 추가", "Add item")}</Button>
          {project.status === "planned" && <Button size="sm" disabled={locked || busy || !facts.can_start} onClick={() => run({ kind: "start" })}>{tr("프로젝트 시작", "Start project")}</Button>}
          {facts.stop_modes.map((kind) => <Button key={kind} size="sm" variant={kind === "finish" ? "secondary" : "destructive"} disabled={busy || !online} onClick={() => run({ kind })}>
            {kind === "finish" ? tr("현재 단계 마무리", "Finish current stage") : tr("즉시 중단", "Stop now")}
          </Button>)}
          {project.control !== "running" && <Button size="sm" disabled={locked || busy || !facts.can_resume} onClick={() => run({ kind: "resume" })}>{tr("재개", "Resume")}</Button>}
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => void refresh()}>{tr("새로고침", "Refresh")}</Button>
          <Button size="sm" variant="ghost" onClick={copy}>{tr("상태 복사", "Copy status")}</Button>
        </div>
        <div className="text-[var(--fg-muted)]">
          {tr("마지막 확인", "Last checked")} {seoulTime(observed)}
          {facts.unknown > 0 ? <> · {tr(`상태를 확인하지 못한 실행이 ${facts.unknown}개 있어요`, `${facts.unknown} runs could not be checked`)}</> : null}
        </div>
        {(!connected || !online) && <span role="alert">{tr("연결이 끊겼어요. 다시 연결한 뒤 변경할 수 있어요.", "Disconnected. Reconnect to make changes.")}</span>}
        {connected && online && locked && <span>{tr("최신 상태를 확인하기 전까지 변경을 잠갔어요.", "Changes are locked until the latest state is confirmed.")}</span>}
        {facts.edit_denied && <span>{tr("세션과 실행이 모두 끝난 뒤 편집하고 재개할 수 있어요.", "Editing and resuming require all sessions and runs to settle.")}</span>}
        {selection === "+" ? <ProjectItemForm {...props} /> : task && <ExistingItem key={task.id} {...props} task={task} />}
        {dialog}
      </div>
    </AgentDetailSection>
    {message && <span role="status" className="col-span-full text-[13px] [overflow-wrap:anywhere]">{message}</span>}
  </>;
}
