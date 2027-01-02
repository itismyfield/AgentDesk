import { Check, ChevronsUpDown } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { matchPath, useLocation, useNavigate } from "react-router";
import { ROW_HOVER_CLASS, cn } from "../common/KitPrimitives";
import { focusMenuItem, handleMenuKeys } from "../common/menuKeys";
import { timelineSearch } from "./projectView";
import { useProjectScope, type WorkspaceEntry } from "./workspaces";

export function WorkspaceMark({ workspace, className }: { workspace: WorkspaceEntry; className?: string }) {
  return (
    <span
      aria-hidden
      className={cn("grid size-[22px] shrink-0 place-items-center rounded-[6px] text-[11px] leading-none font-semibold text-white", className)}
      style={{ background: workspace.color }}
    >
      {[...workspace.name][0]?.toUpperCase()}
    </span>
  );
}

export function WorkspaceSwitcher({ isKo, compact = false }: { isKo: boolean; compact?: boolean }) {
  const scope = useProjectScope();
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const { pathname, search } = useLocation();
  const navigate = useNavigate();
  useEffect(() => {
    if (!open) return;
    focusMenuItem(menu.current, '[aria-checked="true"]');
    const onPointer = (event: PointerEvent) => {
      if (!root.current?.contains(event.target as Node)) setOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopPropagation();
      setOpen(false);
      trigger.current?.focus();
    };
    document.addEventListener("pointerdown", onPointer);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onPointer);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [open]);
  if (!scope) return null;
  const { workspace, workspaces, selectWorkspace } = scope;
  const choose = (id: string) => {
    setOpen(false);
    trigger.current?.focus();
    if (id === workspace.id) return;
    selectWorkspace(id);
    if (matchPath({ path: "/projects", end: false }, pathname)) {
      const params = new URLSearchParams(search);
      void navigate(params.get("view") === "timeline" ? `/projects?${timelineSearch(params, { ws: id })}` : params.get("view") === "folders" ? "/projects?view=folders" : "/projects");
    }
  };
  const label = isKo ? `워크스페이스: ${workspace.name}` : `Workspace: ${workspace.name}`;
  return (
    <div
      ref={root}
      className="relative min-w-0 flex-1"
      onKeyDown={(event) => { if (open) handleMenuKeys(event, menu.current, () => setOpen(false)); }}
    >
      <button
        ref={trigger}
        type="button"
        data-testid="workspace-switcher"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={label}
        title={compact ? label : undefined}
        onClick={() => setOpen((value) => !value)}
        className={cn(
          "flex h-9 w-full min-w-0 items-center gap-2 rounded-[var(--r-sm)] border-0 bg-transparent px-1.5 text-left pointer-coarse:h-11",
          compact && "justify-center px-0",
          ROW_HOVER_CLASS,
        )}
      >
        <WorkspaceMark workspace={workspace} />
        {compact ? null : (
          <>
            <span className="min-w-0 truncate text-[13.5px] leading-5 font-semibold text-[var(--fg)]">{workspace.name}</span>
            <ChevronsUpDown size={13} aria-hidden className="shrink-0 text-[var(--fg-faint)]" />
          </>
        )}
      </button>
      {open ? (
        <div
          ref={menu}
          role="menu"
          aria-label={isKo ? "워크스페이스 고르기" : "Choose a workspace"}
          className="absolute top-full left-0 z-40 mt-1 w-56 rounded-[var(--r-lg)] bg-[var(--bg-2)] p-1 shadow-[var(--shadow-md)]"
        >
          {workspaces.map((entry) => (
            <button
              key={entry.id}
              type="button"
              role="menuitemradio"
              aria-checked={entry.id === workspace.id}
              onClick={() => choose(entry.id)}
              className={cn("flex h-9 w-full items-center gap-2 rounded-[var(--r-sm)] border-0 bg-transparent px-2 text-left text-[13.5px] text-[var(--fg)] pointer-coarse:h-11", ROW_HOVER_CLASS)}
            >
              <WorkspaceMark workspace={entry} className="size-5" />
              <span className="min-w-0 flex-1 truncate">{entry.name}</span>
              {entry.id === workspace.id ? <Check size={14} aria-hidden className="text-[var(--fg-muted)]" /> : null}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}
