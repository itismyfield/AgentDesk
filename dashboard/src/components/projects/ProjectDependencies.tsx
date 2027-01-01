import { useIsFetching, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useState, type PointerEvent } from "react";
import type { Project, ProjectItem } from "../../api/projects";
import { plainLine } from "../../lib/plainLine";
import { readLocalStorageValue, removeLocalStorageValue, writeLocalStorageValue } from "../../lib/useLocalStorage";
import { cn, TONE_COLOR } from "../common/KitPrimitives";
import { boardKey, projectKey, type Board } from "./projectQueries";
import { connections, crosses, edgeKey, layout, place, readTies, retained, width, type Point, type Tie } from "./projectTies";
import { cardName, itemNumber, itemState, stageName, type Tr } from "./projectView";

type Props = {
  project: Project; board: Board; visible: Map<string, number>; selectedId: string | null;
  tr: Tr; onMoreFinished: () => void;
};
const profileKey = "agentdesk.project-ties.profile";
const control = "min-h-11 min-w-11 rounded-[var(--r-sm)] border border-[var(--line)] bg-[var(--bg)] px-2 text-[var(--fg)] hover:bg-[var(--bg-3)] aria-pressed:bg-[var(--accent-soft)] disabled:opacity-50";
const row = "flex flex-wrap items-center gap-1.5";
const pointList = (points: Point[]) => points.map(({ x, y }) => `${x},${y}`).join(" ");

export default function ProjectDependencies(props: Props) {
  const { tr, project, selectedId } = props;
  const [open, setOpen] = useState(false);
  const [profile, setProfile] = useState(() => readLocalStorageValue<string>(profileKey, "", {
    validate: (value): value is string => typeof value === "string", warnOnInvalid: false,
  }));
  const storage = JSON.stringify(["project-ties", profile.trim(), project.workspace_id, project.id, "list", selectedId]);
  return <div className="grid min-w-0 gap-2 text-[13px]">
    <div className={row}>
      <button type="button" className={control} aria-expanded={open} onClick={() => setOpen(!open)}>
        {open ? tr("의존선 닫기", "Hide dependencies") : tr("의존선 보기", "Show dependencies")}
      </button>
      {open && <label className={row}>{tr("표시 사용자", "View profile")}
        <input className={cn(control, "w-32")} placeholder={tr("이 브라우저", "This browser")}
          defaultValue={profile} onKeyDown={(event) => { if (event.key === "Enter") event.currentTarget.blur(); }}
          onBlur={({ target }) => {
            setProfile(target.value.trim());
            writeLocalStorageValue(profileKey, target.value.trim());
          }} />
      </label>}
    </div>
    {open && <Dependencies {...props} storage={storage} key={storage} />}
  </div>;
}

function useConnections({ project, board, visible }: Props) {
  const client = useQueryClient();
  const [scope, setScope] = useState<Set<string> | null>(() => new Set(visible.keys()));
  if (scope && [...visible.keys()].some((id) => !scope.has(id))) setScope(new Set([...scope, ...visible.keys()]));
  const boardQuery = boardKey(project.id);
  const projectQuery = projectKey(project.id);
  const refreshing = useIsFetching({ queryKey: boardQuery }) + useIsFetching({ queryKey: projectQuery });
  const stale = [boardQuery, projectQuery].some((key) => {
    const state = client.getQueryState(key);
    return state?.isInvalidated || state?.error;
  });
  const tasks = new Map(project.controls?.tasks.map((task) => [task.id, task]));
  const keys = new Set<string>();
  const items = new Map(board.items.map((item) => [item.id, item]));
  let complete = !board.finishedCursor && !refreshing && !stale && items.size === project.counts.total && tasks.size === items.size;
  let failed = false;
  for (const item of board.items) {
    if (scope && !scope.has(item.id)) {
      complete = false;
      continue;
    }
    const task = tasks.get(item.id);
    if (item.project_id !== project.id || !task || task.revision !== item.revision ||
      !Array.isArray(task.depends_on) || !task.depends_on.every((id) => typeof id === "string" && id)) {
      failed = true;
      continue;
    }
    for (const from of task.depends_on) {
      if (!items.has(from)) complete = false;
      keys.add(edgeKey(from, item.id));
    }
  }
  const retry = failed && !refreshing ? () => client.invalidateQueries({ queryKey: boardQuery }) : undefined;
  return { keys, items, complete: complete && !failed, retry, all: !scope, showAll: () => setScope(null) };
}

function useTies(storage: string, complete: boolean, keys: Set<string>) {
  const [ties, setTies] = useState(() => readTies(storage));
  const [undo, setUndo] = useState<Tie[] | null>(null);
  useEffect(() => {
    if (!complete) return;
    const missing = (tie: Tie) => tie.members.some((key) => !keys.has(key));
    if (ties.some(missing)) setTies(retained(ties, keys));
    if (undo?.some(missing)) setUndo(retained(undo, keys));
  }, [complete, keys, ties, undo]);
  useEffect(() => {
    if (ties.length) writeLocalStorageValue(storage, { version: 1, ties });
    else removeLocalStorageValue(storage);
  }, [storage, ties]);
  return { ties, setTies, undo, setUndo };
}

function Dependencies(props: Props & { storage: string }) {
  const { project, board, visible, selectedId, storage, tr } = props;
  const { keys, items, complete, retry, all, showAll } = useConnections(props);
  const { ties, setTies, undo, setUndo } = useTies(storage, complete, keys);
  const [active, setActive] = useState<number>();
  const [trace, setTrace] = useState("");
  const [draft, setDraft] = useState<string[] | null>(null);
  const [plain, setPlain] = useState(false);
  const [grouped, setGrouped] = useState(false);
  const [near, setNear] = useState(selectedId ?? "");
  const [zoom, setZoom] = useState(1);
  const [drag, setDrag] = useState<{ pointer: number; start: Point; point: Point; tie?: Tie; before: string[] }>();
  const marker = useId();

  const known = new Set(keys);
  if (!complete) for (const tie of ties) for (const key of tie.members) known.add(key);
  const edges = connections(known, items);
  const shown = edges.filter(({ key, from, to }) => keys.has(key) && visible.has(from) && visible.has(to) && (!near || near === from || near === to));
  const onScreen = new Set(shown.map(({ key }) => key));
  const groups = grouped ? new Map(project.board?.map(({ id }) => [id, stageName(project.board, id, tr)])) : null;
  const moving = drag?.tie;
  const displayed = plain ? [] : ties.map((tie) => drag?.tie?.id === tie.id ? { ...tie, ...drag.point } : tie);
  const graph = layout(shown, displayed, groups, visible);
  const traced = shown.find(({ key }) => key === trace);
  const current = ties.find(({ id }) => id === active);
  const members = new Set(current?.members);
  const pairs = new Set(edges.filter(({ key }) => members.has(key)).map(({ pair }) => pair));
  const total = edges.filter(({ pair }) => pairs.has(pair)).length;
  const picked = draft?.filter((key) => keys.has(key)) ?? [];
  const highlighted = new Set(draft ? picked : trace ? [trace] : members);
  const counts = (list: string[]) => {
    const n = list.filter((key) => onScreen.has(key)).length;
    return tr(`전체 ${list.length} · 보임 ${n} · 숨김 ${list.length - n}`, `${list.length} total · ${n} visible · ${list.length - n} hidden`);
  };
  const choose = (id?: number) => {
    setActive(id);
    setTrace("");
    setDraft(null);
  };
  const change = (next: Tie[], selected?: number) => {
    setUndo(ties);
    setTies(next);
    choose(selected);
  };
  const bind = () => {
    const id = Math.max(0, ...ties.map((tie) => tie.id)) + 1;
    const { x, y } = Array.from({ length: ties.length + 1 }, (_, i) => ({
      x: 260 + (i % 5) * 60, y: 104 + Math.floor(i / 5) * 64,
    })).find((p) => ties.every((tie) => Math.abs(tie.x - p.x) >= 30 || Math.abs(tie.y - p.y) >= 32))!;
    change([...ties, { id, x, y, members: [...picked].sort() }], id);
  };
  const move = (tie: Tie, point: Point) => change(ties.map((t) => t.id === tie.id ? { ...t, ...point } : t), tie.id);
  const directions = [
    ["ArrowLeft", tr("왼쪽", "Left"), -16, 0], ["ArrowRight", tr("오른쪽", "Right"), 16, 0],
    ["ArrowUp", tr("위", "Up"), 0, -16], ["ArrowDown", tr("아래", "Down"), 0, 16],
  ] as const;
  const shift = (tie: Tie, dx: number, dy: number) => move(tie, place({ x: tie.x + dx, y: tie.y + dy }, graph.height));
  const toggle = (key: string) => {
    if (!draft) choose();
    setPlain(false);
    setDraft(picked.includes(key) ? picked.filter((k) => k !== key) : [...picked, key]);
  };
  const focusEdge = (key: string) => {
    setDraft(null);
    setTrace(trace === key ? "" : key);
  };
  const position = (event: PointerEvent<HTMLDivElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    return { x: (event.clientX - rect.left) / zoom, y: (event.clientY - rect.top) / zoom };
  };
  const start = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || drag) return;
    const tie = draft ? undefined : displayed.find(({ id }) => id === Number((event.target as Element).closest("[data-tie]")?.getAttribute("data-tie")));
    if (!tie && !draft) return;
    event.currentTarget.setPointerCapture?.(event.pointerId);
    if (tie) choose(tie.id);
    const point = position(event);
    setDrag({ start: point, point: tie ?? point, tie, pointer: event.pointerId, before: picked });
  };
  const update = (event: PointerEvent<HTMLDivElement>, end: boolean) => {
    if (!drag || drag.pointer !== event.pointerId) return;
    const { tie, start } = drag;
    let point = position(event);
    if (tie) {
      point = place({ x: tie.x + point.x - start.x, y: tie.y + point.y - start.y }, graph.height);
      if (end && (point.x !== tie.x || point.y !== tie.y)) move(tie, point);
    } else {
      const hits = graph.lines.filter(({ points }) => crosses(drag.point, point, points));
      setDraft([...new Set([...picked, ...hits.map(({ key }) => key)])]);
    }
    setDrag(end ? undefined : { ...drag, point });
  };
  const cancel = () => {
    setDrag(undefined);
    choose();
  };
  const state = (item?: ProjectItem) => item && itemState(item, tr);
  const tieName = (id: number) => tr(`타이 ${id}`, `Tie ${id}`);
  return <section aria-label={tr("의존선", "Dependencies")} className="grid min-w-0 grid-cols-1 gap-2 rounded-[var(--r-lg)] border border-[var(--line)] p-3"
    onKeyDown={(event) => { if (event.key === "Escape") cancel(); }}>
    <div className={row}>
      {draft ? <>
        <button className={control} disabled={picked.length < 2} onClick={bind}>{tr(`${picked.length}개 묶기`, `Tie ${picked.length}`)}</button>
        <button className={control} onClick={cancel}>{tr("취소", "Cancel")}</button>
        <span>{tr("선을 가로지르거나 아래 목록에서 선택하세요.", "Sweep across lines or select connections below.")}</span>
      </> : <button className={control} onClick={() => { choose(); setPlain(false); setDraft([]); }}>{tr("선 묶기", "Bundle lines")}</button>}
      <button className={control} aria-pressed={plain} onClick={() => { cancel(); setPlain(!plain); }}>{tr("원래 선 보기", "Original lines")}</button>
      <button className={control} disabled={!undo} onClick={() => { if (undo) setTies(undo); setUndo(null); cancel(); setPlain(false); }}>{tr("되돌리기", "Undo")}</button>
      <button className={control} disabled={!ties.length} onClick={() => change([])}>{tr("초기화", "Reset ties")}</button>
    </div>
    <div className={row}>
      <button className={control} aria-pressed={grouped} onClick={() => setGrouped(!grouped)}>{tr("단계별 집계", "Group by stage")}</button>
      <select className={cn(control, "max-w-full")} aria-label={tr("일감 주변 보기", "Item neighborhood")} value={near} onChange={(event) => setNear(event.target.value)}>
        <option value="">{tr("모든 일감", "All items")}</option>
        {board.items.map((item) => <option key={item.id} value={item.id}>{tr("주변", "Around")} · {[itemNumber(item), plainLine(item.title)].filter(Boolean).join(" ")}</option>)}
      </select>
      <button className={control} disabled={zoom <= 0.5} onClick={() => setZoom(zoom - 0.25)} aria-label={tr("축소", "Zoom out")}>−</button>
      {zoom * 100}%
      <button className={control} disabled={zoom >= 2} onClick={() => setZoom(zoom + 0.25)} aria-label={tr("확대", "Zoom in")}>+</button>
    </div>
    <div className="min-w-0 max-h-96 overflow-auto rounded-[var(--r-sm)] bg-[var(--bg-1)]">
      <div className={cn("relative select-none", draft && "touch-none cursor-crosshair")} style={{ width: width * zoom, height: graph.height * zoom }}
        onPointerDown={start} onPointerMove={(event) => update(event, false)} onPointerUp={(event) => update(event, true)}
        onPointerCancel={() => { if (drag && !drag.tie) setDraft(drag.before); setDrag(undefined); }}>
        <svg aria-hidden width="100%" height="100%" viewBox={`0 0 ${width} ${graph.height}`}>
          <defs>
            <marker id={marker} markerWidth="8" markerHeight="10" refX="8" refY="5" orient="auto" markerUnits="userSpaceOnUse">
              <path d="M0 0L8 5L0 10Z" fill="context-stroke" />
            </marker>
          </defs>
          {[graph.left, graph.right].map(({ nodes }, side) => nodes.map(({ id, label, keys, y, height }) => {
            const hit = keys.some((key) => highlighted.has(key));
            const x = side ? width - 76 : 76;
            const task = hit && traced ? (side ? traced.to : traced.from) : null;
            const caption = task ? cardName(items.get(task), task) : label;
            return <g key={JSON.stringify([side, id])} data-node={task ?? id} data-highlighted={hit}>
              <rect x={x - 70} y={y - height / 2} width="140" height={height} rx="7"
                fill={hit ? "var(--accent-soft)" : "var(--bg-3)"} stroke={hit ? "var(--accent)" : "var(--line)"} />
              <text x={x} y={y + 4} textAnchor="middle" fontSize="12" fill="var(--fg)">
                <title>{caption}</title>{caption.length > 10 ? caption.slice(0, 9) + "…" : caption}{!task && grouped && ` · ${keys.length}`}
              </text>
            </g>;
          }))}
          {graph.lines.map(({ key, name, points, source, target }) => {
            const hit = highlighted.has(key);
            return <polyline key={key} data-connection={name} points={pointList(points)} markerEnd={`url(#${marker})`}
              opacity={highlighted.size && !hit ? 0.35 : 1} strokeWidth={hit ? 3.5 : 2} strokeLinejoin="round" fill="none"
              stroke={TONE_COLOR[state(source)?.tone ?? "neutral"]}>
              <title>{name} · {state(source)?.text} → {state(target)?.text}</title>
            </polyline>;
          })}
          {drag && !moving && <polyline points={pointList([drag.start, drag.point])} stroke="var(--accent)" strokeDasharray="5 4" />}
        </svg>
        {displayed.map(({ id, x, y, members }) => <button key={id} disabled={!!draft} data-tie={id} aria-label={tieName(id)} aria-pressed={id === active}
          onFocus={() => choose(id)} onClick={() => choose(id)}
          onKeyDown={(event) => {
            const direction = directions.find(([key]) => event.key === key);
            if (!direction) return;
            event.preventDefault();
            shift({ id, x, y, members }, direction[2], direction[3]);
          }}
          className="absolute flex size-11 -translate-x-1/2 -translate-y-1/2 touch-none cursor-move disabled:pointer-events-none items-center justify-center bg-transparent"
          style={{ left: x * zoom, top: y * zoom }}>
          <span className={cn("relative w-5 rounded border-2", id === active ? "border-[var(--accent)]" : "border-[var(--fg-muted)]")}
            style={{ height: Math.max(16, Math.min(54, members.length * 7 + 6) * zoom) }}>
            <span className="absolute bottom-full left-1/2 -translate-x-1/2 rounded bg-[var(--bg-3)] px-1">{id}</span>
          </span>
        </button>)}
      </div>
    </div>
    {!shown.length && <span>{tr("현재 범위에서 보이는 연결이 없어요.", "No connections visible in this scope.")}</span>}
    {!plain && !draft && ties.length > 0 && <div className={row}>
      {ties.map(({ id, members }) => <button className={control} key={id} aria-pressed={id === active} onFocus={() => choose(id)}
        onClick={() => choose(id)}>{tieName(id)} · {members.length}</button>)}
    </div>}
    {current && !plain && <>
      <div aria-live="polite">{tieName(current.id)} · {members.size}/{total} {tr("같은 단계 쌍", "in these stage pairs")} · {counts(current.members)}</div>
      <div className={row}>
        {edges.filter(({ key }) => members.has(key)).map(({ key, name }) =>
          <button key={key} className={control} aria-pressed={key === trace} onClick={() => focusEdge(key)}>{name}</button>)}
      </div>
      <div className={row}>
        {directions.map(([key, label, dx, dy]) =>
          <button className={control} key={key} onClick={() => shift(current, dx, dy)}>{label}</button>)}
        <button className={control} onClick={() => change(ties.filter((tie) => tie !== current))}>{tr("타이 해제", "Release tie")}</button>
      </div>
    </>}
    <div className={row}>
      <strong>{tr("연결 목록", "Connections")}</strong>
      <span role="status">{!complete && tr("일부 확인 · ", "Partial · ")}{counts([...known])}</span>
      {!all && !complete && <button className={control} onClick={showAll}>{tr("전체 연결 보기", "All connections")}</button>}
      {all && board.finishedCursor && <button className={control} onClick={props.onMoreFinished}>{tr("끝난 일감 더 보기", "More finished items")}</button>}
      {retry && <button className={control} onClick={retry}>{tr("다시 시도", "Retry")}</button>}
    </div>
    <ul className="m-0 max-h-64 list-none overflow-auto p-0">
      {edges.map(({ key, name, source, target }) => <li key={key} className={cn(row, "border-t border-[var(--line-soft)]", highlighted.has(key) && "bg-[var(--accent-soft)]")}>
        <label className="flex min-h-11 min-w-11 flex-1 items-center gap-2 [overflow-wrap:anywhere]">
          <input type="checkbox" aria-label={name} disabled={!keys.has(key)} checked={picked.includes(key)} onChange={() => toggle(key)} />
          <span>{name} · {state(source)?.text} → {state(target)?.text}
            <span className="block text-xs text-[var(--fg-muted)]">{plainLine(source?.title ?? "")} → {plainLine(target?.title ?? "")}</span>
          </span>
        </label>
        {!keys.has(key) ? tr("미확인", "Unverified") : !onScreen.has(key) && tr("숨김", "Hidden")}
        {ties.filter((tie) => tie.members.includes(key)).map(({ id }) => <span key={id}>{tieName(id)}</span>)}
        <button className={control} aria-label={tr(`${name} 추적`, `Trace ${name}`)} aria-pressed={trace === key} onClick={() => focusEdge(key)}>{tr("추적", "Trace")}</button>
      </li>)}
    </ul>
  </section>;
}
