import { FolderKanban, Lock } from "lucide-react";
import { Link } from "react-router";
import type { Project } from "../../api/projects";
import { formatRelativeTime } from "../../app/shellFormatting";
import { Cap, KitCard, MeterBar, ROW_HOVER_CLASS, StatusDot, cn } from "../common/KitPrimitives";
import { NotConnected } from "../common/NotConnected";
import ProjectCreate from "./ProjectCreate";
import { countsLine, isOpenProject, percent, progressOf, projectPath, projectStatusLabel, projectTone, type Tr } from "./projectView";

const GROUPS: Array<{ id: string; label: [string, string]; has: (project: Project) => boolean }> = [
  { id: "active", label: ["진행 중", "Active"], has: (project) => project.status === "active" && isOpenProject(project) },
  { id: "planned", label: ["준비됨", "Planned"], has: (project) => project.status !== "active" && isOpenProject(project) },
  { id: "done", label: ["끝남", "Done"], has: (project) => !isOpenProject(project) },
];

function ProjectRow({ project, isKo, tr }: { project: Project; isKo: boolean; tr: Tr }) {
  const ratio = progressOf(project);
  return (
    <Link
      data-project-id={project.id}
      to={projectPath(project.id)}
      className={cn("flex min-h-12 min-w-0 items-center gap-x-4 gap-y-1 border-t border-[var(--line-soft)] px-3 py-2.5 first:border-t-0 max-[899px]:flex-wrap sm:px-4", ROW_HOVER_CLASS)}
    >
      <StatusDot tone={projectTone(project)} />
      <span className="grid min-w-0 flex-1">
        <span className="flex min-w-0 items-center gap-1.5 text-[13.5px] leading-5 font-medium text-[var(--fg)]">
          <span className="truncate">{project.name}</span>
          {project.private ? <Lock size={12} role="img" aria-label={tr("비공개", "Private")} className="shrink-0 text-[var(--fg-faint)]" /> : null}
        </span>
        <Cap className="truncate">{projectStatusLabel(project, tr)} · {countsLine(project, tr)}</Cap>
      </span>
      <span className="flex shrink-0 items-center gap-3 max-[899px]:w-full max-[899px]:pl-6">
        <MeterBar ratio={ratio} tone="ok" className="w-28 max-[899px]:w-auto max-[899px]:flex-1" />
        <span className="w-9 text-right text-xs text-[var(--fg-dim)] tabular-nums">{percent(ratio)}%</span>
        <Cap className="w-24 truncate text-right tabular-nums">{formatRelativeTime(Date.parse(project.updated_at), isKo)}</Cap>
      </span>
    </Link>
  );
}

export default function ProjectList({ projects, workspaceName, isKo, tr }: { projects: Project[]; workspaceName: string; isKo: boolean; tr: Tr }) {
  return (
    <div data-testid="project-list" className="grid min-w-0 gap-5 [overflow-wrap:anywhere]">
      <ProjectCreate tr={tr} />
      {projects.length === 0 ? (
        <NotConnected icon={FolderKanban} title={tr(`${workspaceName}에는 아직 프로젝트가 없어요`, `No projects in ${workspaceName} yet`)}>
          {tr("프로젝트는 엄브렐라 이슈 하나와 그 아래 이슈들로 이루어져요.", "A project is one umbrella issue and the issues under it.")}
        </NotConnected>
      ) : null}
      {GROUPS.map(({ id, label, has }) => {
        const rows = projects.filter(has);
        return rows.length ? (
          <section key={id} aria-label={tr(...label)} className="grid min-w-0 gap-1.5">
            <h2 className="m-0 px-1 text-[13px] leading-5 font-semibold">{tr(...label)} <span className="font-medium text-[var(--fg-muted)] tabular-nums">{rows.length}</span></h2>
            <KitCard>{rows.map((project) => <ProjectRow key={project.id} project={project} isKo={isKo} tr={tr} />)}</KitCard>
          </section>
        ) : null;
      })}
    </div>
  );
}
