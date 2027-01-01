// Copyright (c) 2026 itismyfield. Clean-room implementation written from public preview specs (itismyfield/agentdesk-ui-kit@d8a98a95382dfeed2a9dc5ae97da88ddd7ca9379); holds no affectUI Pro source.
import { useId, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent, type ReactNode, type RefObject } from 'react';
import { CornerLeftUp, Plus, X } from 'lucide-react';
import { WorkflowSettings } from './workflow-settings';

export interface WorkflowNode {
  id: string;
  title: string;
  kind: 'tool' | 'agent';
  tag: ReactNode;
  icon: ReactNode;
  status: string;
  active: boolean;
  description: string;
  detail: string;
  error?: string;
  returns: { reason: string; to: string; label: string }[];
  parents: string[];
}
export interface WorkflowChoice { id: string; name: string; description: string; icon: ReactNode }
interface Props {
  rows: WorkflowNode[][];
  selected?: string;
  onSelect: (id?: string) => void;
  onConnect: (from: string, to: string) => void;
  palette: WorkflowChoice[];
  onAdd: (type: string, parent?: string) => void;
  disabled: boolean;
  children: ReactNode;
}
type Placed = WorkflowNode & { x: number; y: number; w: number; h: number };
type Point = { x: number; y: number };
type Link = Point & { from: string; target?: string };
function useSize(ref: RefObject<HTMLElement | null>) {
  const [size, setSize] = useState({ w: 0, h: 0 });
  useLayoutEffect(() => {
    const node = ref.current; if (!node) return;
    const update = () => setSize(prev => prev.w === node.offsetWidth && prev.h === node.offsetHeight ? prev : { w: node.offsetWidth, h: node.offsetHeight });
    update(); if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(update); observer.observe(node); return () => observer.disconnect();
  }, [ref]);
  return size;
}

function arrange(rows: WorkflowNode[][], width: number, heights: Map<string, number>) {
  const w = Math.min(272, width - 54);
  const stack = rows.some(row => row.length * (w + 44) + 20 > width);
  const nodes = new Map<string, Placed>();
  const groups: { y: number; h: number }[] = [];
  let y = 90;
  for (const row of rows) {
    const together = stack && row.length > 1;
    const start = y - 34;
    if (together) y += 48;
    let bottom = y;
    for (const [i, n] of row.entries()) {
      const parent = n.parents.length === 1 && nodes.get(n.parents[0]);
      const center = (width - w) / 2;
      const pitch = Math.min(w + 72, (width - 24) / row.length);
      const x = stack ? center : row.length === 1 && parent ? parent.x : center + (i - (row.length - 1) / 2) * pitch;
      const h = heights.get(n.id) ?? 144;
      nodes.set(n.id, { ...n, x, y, w, h });
      bottom = Math.max(bottom, y + h);
      if (stack) y = bottom + 80;
    }
    if (together) groups.push({ y: start, h: bottom + 22 - start });
    y = bottom + (together ? 98 : 80);
  }
  return { nodes, groups, height: y };
}

const outPoint = (n: Placed) => ({ x: n.x + n.w / 2, y: n.y + n.h });
const inPoint = (n: Placed) => ({ x: n.x + n.w / 2, y: n.y });
function curve(a: Point, b: Point) {
  const t = Math.max(28, Math.abs(b.y - a.y) / 2);
  return `M${a.x} ${a.y}C${a.x} ${a.y + t} ${b.x} ${b.y - t} ${b.x} ${b.y}`;
}

function route(from: Placed, to: Placed, nodes: Placed[], width: number) {
  const a = outPoint(from), b = inPoint(to);
  const between = nodes.filter(n => n.y > from.y && n.y < to.y);
  const clear = between.every(n => n.x > Math.max(a.x, b.x) || n.x + n.w < Math.min(a.x, b.x));
  if (b.y > a.y && clear) return curve(a, b);
  const side = a.x + b.x < width || (a.x + b.x === width && !between.some(n => n.parents.includes(from.id)));
  const rail = side ? width - 16 : 16;
  return `M${a.x} ${a.y}v12Q${a.x} ${a.y+20} ${a.x+(side?8:-8)} ${a.y+20}H${rail}V${b.y-42}H${b.x}V${b.y}`;
}

function returnPath(n: Placed, target: Placed, width: number, index: number) {
  const middle = width / 2;
  const start = n.x + n.w / 2, finish = target.x + target.w / 2;
  const right = start === middle ? (finish === middle ? index % 2 === 0 : finish > middle) : start > middle;
  const rail = right ? width - 7 - index * 4 : 7 + index * 4;
  const x = n.x + (right ? n.w : 0), end = target.x + (right ? target.w : 0);
  const path = `M${x} ${n.y + 80 + index * 8}H${rail}`;
  if (target === n) {
    const loop = x + (right ? 1 : -1) * Math.min(24, Math.abs(rail - x));
    return `M${x} ${n.y + 80}H${loop}V${n.y+35}H${end + (right ? 4 : -4)}`;
  }
  if ((finish - middle) * (start - middle) < 0) return path + `V${target.y-16}H${finish+40}V${target.y-4}`;
  return path + `V${target.y + 28}H${end + (right ? 4 : -4)}`;
}

function AddMenu({ palette, onPick, onClose }: {
  palette: WorkflowChoice[]; onPick: (type: string) => void; onClose: () => void;
}) {
  const box = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => { box.current?.showModal?.(); }, []);
  return <dialog ref={box} className="aui-workflow-builder-addmenu" aria-label="단계 추가" onCancel={onClose}
    onClick={e => { if (e.target === box.current) onClose(); }}>
    <div className="aui-workflow-builder-palette-head"><span>단계 추가</span>
      <button type="button" className="aui-workflow-builder-icon" aria-label="추가 목록 닫기" onClick={onClose}><X aria-hidden /></button>
    </div>
    <div className="aui-workflow-builder-addlist">
      {palette.map((t, i) => <button key={t.id} type="button" data-add-item className="aui-workflow-builder-palette-item"
        onClick={() => onPick(t.id)} onKeyDown={e => {
          const all = box.current?.querySelectorAll<HTMLElement>('[data-add-item]');
          if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault();
            all?.[(i + (e.key === 'ArrowDown' ? 1 : -1) + palette.length) % palette.length].focus();
          }
        }}>
        <span className="aui-workflow-builder-palette-icon" aria-hidden>{t.icon}</span>
        <span className="aui-workflow-builder-palette-text"><span>{t.name}</span><small>{t.description}</small></span>
      </button>)}
    </div>
  </dialog>;
}

export function WorkflowCanvas({ rows, selected, onSelect, onConnect, onAdd, palette, disabled, children }: Props) {
  const canvas = useRef<HTMLDivElement>(null);
  const root = useRef<HTMLDivElement>(null);
  const narrow = (useSize(root).w || 1100) < 1010;
  const width = useSize(canvas).w || 750;
  const marker = useId();
  const [heights, setHeights] = useState(new Map<string, number>());
  const [addMenu, setAddMenu] = useState<string | null>(null);
  const [draftLink, setDraftLink] = useState<Link | null>(null);
  const { nodes, groups, height } = arrange(rows, width, heights);
  const placed = [...nodes.values()];
  const chosen = selected ? nodes.get(selected) : undefined;
  const source = draftLink && nodes.get(draftLink.from);
  const ids = JSON.stringify(placed.map(n => n.id));
  useLayoutEffect(() => {
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(entries => setHeights(prev => {
      const next = new Map(prev);
      for (const { target } of entries) {
        const el = target as HTMLElement;
        if (el.offsetHeight) next.set(el.dataset.stageId!, el.offsetHeight);
      }
      return next;
    }));
    canvas.current?.querySelectorAll('[data-stage-id]').forEach(el => observer.observe(el));
    return () => observer.disconnect();
  }, [ids]);

  function linkAt(e: ReactPointerEvent, from: string) {
    const rect = canvas.current!.getBoundingClientRect();
    const x = e.clientX - rect.left, y = e.clientY - rect.top;
    let best: string | undefined, bestD = 28;
    for (const n of placed) {
      if (from === n.id || n.parents.includes(from)) continue;
      const inside = x >= n.x && x <= n.x + n.w && y >= n.y && y <= n.y + n.h;
      const d = inside ? 0 : Math.hypot(x - (n.x + n.w / 2), y - n.y);
      if (d < bestD) { bestD = d; best = n.id; }
    }
    return { from, x, y, target: best };
  }

  function addNode(type: string) {
    const parent = addMenu || undefined;
    setAddMenu(null);
    if (!disabled && palette.some(t => t.id === type)) onAdd(type, parent);
  }

  return <div ref={root} className="aui-workflow-builder-shell aui-workflow-builder"
    onKeyDown={e => { if (e.key === 'Escape' && !e.defaultPrevented && chosen && !narrow && addMenu === null) onSelect(); }}>
    <style>{styles}</style>
    <div ref={canvas} className="aui-workflow-builder-canvas" style={{ height }}>
      <svg className="aui-workflow-builder-edges" width={width} height={height} aria-hidden>
        <defs><marker id={marker} markerWidth={7} markerHeight={7} refX={5} refY={3} orient="auto">
          <path fill="var(--aui-workflow-builder-logic)" d="M0 0 L6 3 L0 6Z" />
        </marker></defs>
        {placed.flatMap(n => n.parents.map(id => {
          const parent = nodes.get(id);
          return parent && <path key={id+':'+n.id} data-edge-id={id+':'+n.id} className="aui-workflow-builder-edge-line" d={route(parent,n,placed,width)} />;
        }))}
        {groups.map(g => <g key={g.y}>
          <rect x={5} y={g.y} width={width-10} height={g.h} rx={16} fill="var(--aui-workflow-builder-soft)" stroke="var(--aui-workflow-builder-soft-line)" />
          <rect x={width/2-66} y={g.y+10} width={132} height={28} rx={8} fill="var(--aui-app-shell-card)" stroke="var(--aui-workflow-builder-soft-line)" />
          <text x={width/2} y={g.y+29} textAnchor="middle" fill="var(--aui-workflow-builder-accent)" fontWeight={600}>함께 도는 단계</text>
        </g>)}
        {chosen && [...new Set(chosen.returns.map(r => r.to))].map((id, i) => {
          const target = nodes.get(id);
          return target && <path key={id} data-return={id} fill="none" stroke="var(--aui-workflow-builder-logic)" strokeWidth="1.4"
            strokeDasharray="5 5" markerEnd={`url(#${marker})`} d={returnPath(chosen,target,width,i)} />;
        })}
        {source && draftLink && <path fill="none" stroke="var(--aui-workflow-builder-accent)" strokeWidth="2" d={curve(outPoint(source),draftLink)} />}
      </svg>
      {placed.map(n => <button key={n.id} type="button" data-stage-id={n.id} className="aui-workflow-builder-node"
        style={{ left:n.x, top:n.y, width:n.w }} data-selected={selected === n.id || undefined}
        data-snap-target={draftLink?.target === n.id || undefined} aria-pressed={selected === n.id} onClick={() => onSelect(n.id)}>
        <span className="aui-workflow-builder-tag" data-kind={n.kind}>{n.tag}</span>
        <span className="aui-workflow-builder-head">
          <span className="aui-workflow-builder-tile" data-kind={n.kind} aria-hidden>{n.icon}</span>
          <span className="aui-workflow-builder-title" title={n.title}>{n.title}</span>
          <span className="aui-workflow-builder-status" data-tone={n.active ? 'run' : undefined}>{n.status}</span>
        </span>
        <span className="aui-workflow-builder-desc" title={n.description}>{n.description}</span>
        <span className="aui-workflow-builder-well">{n.detail}</span>
        <span className="aui-workflow-builder-returns">{n.returns.map(r => <span key={r.reason}>
          <CornerLeftUp size={13} aria-hidden />{r.reason} → {r.label}
        </span>)}</span>
        {n.error && <span role="alert">{n.error}</span>}
        <span className="aui-workflow-builder-port" data-in aria-hidden />
        {!disabled && <span className="aui-workflow-builder-port" data-out aria-hidden
          onClick={e => e.stopPropagation()} onPointerDown={e => {
            if (!e.isPrimary || e.button !== 0) return;
            e.currentTarget.setPointerCapture(e.pointerId);
            setDraftLink(linkAt(e,n.id));
          }} onPointerMove={e => {
            if (e.currentTarget.hasPointerCapture(e.pointerId)) setDraftLink(linkAt(e,n.id));
          }} onPointerUp={e => {
            if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
            const { target } = linkAt(e,n.id);
            if (target) onConnect(n.id,target);
          }} onLostPointerCapture={() => setDraftLink(null)} />}
      </button>)}
      {!!palette.length && placed.filter(n => !placed.some(other => other.parents.includes(n.id))).map(n =>
        <button key={n.id} type="button" className="aui-workflow-builder-add" disabled={disabled}
          style={{ left: outPoint(n).x, top: outPoint(n).y }} aria-label={`${n.title} 뒤에 단계 추가`} aria-haspopup="dialog"
          onClick={() => setAddMenu(n.id)}><span><Plus aria-hidden /></span></button>)}
      {!!palette.length && <button type="button" className="aui-workflow-builder-new" disabled={disabled} onClick={() => setAddMenu('')}>
        <Plus size={14} aria-hidden />단계 추가
      </button>}
    </div>
    {chosen && <WorkflowSettings key={chosen.id} node={chosen} narrow={narrow} onClose={() => onSelect()}>{children}</WorkflowSettings>}
    {addMenu !== null && <AddMenu palette={palette} onPick={addNode} onClose={() => setAddMenu(null)} />}
  </div>;
}

const P = '.aui-workflow-builder';
const styles = `
.aui-workflow-builder-shell{--aui-workflow-builder-dot:rgba(0,0,0,.16);--aui-workflow-builder-edge:rgba(0,0,0,.2);--aui-workflow-builder-port:rgba(0,0,0,.22);--aui-workflow-builder-field:rgba(0,0,0,.025);--aui-workflow-builder-well:rgba(0,0,0,.028);--aui-workflow-builder-chip:rgba(0,0,0,.035);--aui-workflow-builder-chip-hover:rgba(0,0,0,.06);--aui-workflow-builder-sel-hover:rgba(0,96,226,.13);
--aui-workflow-builder-soft:rgba(0,96,226,.05);--aui-workflow-builder-soft-line:rgba(0,96,226,.26);--aui-workflow-builder-soft-tile:rgba(0,96,226,.1);--aui-workflow-builder-err:#c4320a;--aui-workflow-builder-err-bg:rgba(240,68,56,.055);--aui-workflow-builder-err-line:rgba(240,68,56,.28);--aui-workflow-builder-err-tile:rgba(240,68,56,.1);--aui-workflow-builder-ok:#1e8a4f;--aui-workflow-builder-ok-bg:rgba(95,200,138,.1);
--aui-workflow-builder-agent:#a651f0;--aui-workflow-builder-agent-bg:rgba(166,81,240,.1);--aui-workflow-builder-tool:rgba(0,0,0,.5);--aui-workflow-builder-tool-bg:rgba(0,0,0,.035);--aui-workflow-builder-logic:#b25e00;--aui-workflow-builder-logic-bg:rgba(242,138,46,.1);--aui-workflow-builder-action:#1e8a4f;--aui-workflow-builder-action-bg:rgba(95,200,138,.1);--aui-workflow-builder-trigger:var(--aui-accent,#0070d6);--aui-workflow-builder-trigger-bg:rgba(0,96,226,.08);
--aui-workflow-builder-tip-bg:rgba(0,0,0,.88);--aui-workflow-builder-tip-fg:#fcfcfc;--aui-workflow-builder-scrim:rgba(0,0,0,.16);--aui-workflow-builder-float:0 0 0 .5px rgba(0,0,0,.06),0 1px 1px -1px rgba(0,0,0,.1),0 4px 16px -4px rgba(0,0,0,.08);--aui-workflow-builder-focus:rgba(0,96,226,.7);--aui-workflow-builder-accent:var(--aui-accent,#0070d6);--aui-workflow-builder-on-primary:#fcfcfc;--aui-workflow-builder-ease:cubic-bezier(.22,1,.36,1);--aui-workflow-builder-mono:var(--aui-font-mono,ui-monospace,SFMono-Regular,Menlo,monospace)}
:where(.dark,[data-theme="dark"]) .aui-workflow-builder-shell{--aui-workflow-builder-dot:rgba(255,255,255,.12);--aui-workflow-builder-edge:rgba(255,255,255,.22);--aui-workflow-builder-port:rgba(255,255,255,.26);--aui-workflow-builder-field:rgba(255,255,255,.04);--aui-workflow-builder-well:rgba(255,255,255,.04);--aui-workflow-builder-chip:rgba(255,255,255,.05);--aui-workflow-builder-chip-hover:rgba(255,255,255,.08);--aui-workflow-builder-sel-hover:rgba(79,176,254,.22);
--aui-workflow-builder-soft:rgba(79,176,254,.08);--aui-workflow-builder-soft-line:rgba(79,176,254,.34);--aui-workflow-builder-soft-tile:rgba(79,176,254,.16);--aui-workflow-builder-err:#ff6b5f;--aui-workflow-builder-err-bg:rgba(255,107,95,.08);--aui-workflow-builder-err-line:rgba(255,107,95,.34);--aui-workflow-builder-err-tile:rgba(255,107,95,.16);--aui-workflow-builder-ok:#5fc88a;--aui-workflow-builder-ok-bg:rgba(125,207,159,.14);
--aui-workflow-builder-agent:#b98af0;--aui-workflow-builder-agent-bg:rgba(185,138,240,.16);--aui-workflow-builder-tool:rgba(255,255,255,.55);--aui-workflow-builder-tool-bg:rgba(255,255,255,.05);--aui-workflow-builder-logic:#f2a15c;--aui-workflow-builder-logic-bg:rgba(242,161,92,.14);--aui-workflow-builder-action:#5fc88a;--aui-workflow-builder-action-bg:rgba(125,207,159,.14);--aui-workflow-builder-trigger:var(--aui-accent,#4fb0fe);--aui-workflow-builder-trigger-bg:rgba(79,176,254,.14);
--aui-workflow-builder-tip-bg:#2c2c30;--aui-workflow-builder-tip-fg:rgba(255,255,255,.9);--aui-workflow-builder-scrim:rgba(0,0,0,.45);--aui-workflow-builder-float:0 0 0 .5px rgba(255,255,255,.1),0 4px 16px -4px rgba(0,0,0,.5);--aui-workflow-builder-focus:rgba(77,141,255,.8);--aui-workflow-builder-accent:var(--aui-accent,#4fb0fe);--aui-workflow-builder-on-primary:#111113}
${P}-edges{position:absolute;left:0;top:0;overflow:visible}
${P}-edge-line{fill:none;stroke:var(--aui-workflow-builder-edge);stroke-width:1.25;stroke-linecap:round;transition:stroke 140ms ease}
${P}-node{position:absolute;box-sizing:border-box;display:flex;flex-direction:column;gap:8px;width:272px;text-align:left;border:none;padding:12px 12px 4px;border-radius:10px;background:var(--aui-app-shell-card);box-shadow:var(--aui-app-shell-card-shadow);cursor:pointer;transition:box-shadow 160ms ease,opacity 200ms ease;outline:none;user-select:none}
${P}-node:hover{box-shadow:0 0 0 .5px var(--aui-app-shell-line-strong),0 2px 8px -2px rgba(0,0,0,.12)}
${P}-node[data-selected]{box-shadow:0 0 0 1px var(--aui-workflow-builder-accent),0 1px 2px rgba(0,0,0,.05)}
${P}-node:focus-visible{outline:2px solid var(--aui-workflow-builder-focus);outline-offset:2px}
${P}-node[data-snap-target]{box-shadow:0 0 0 1px var(--aui-workflow-builder-accent),var(--aui-app-shell-shadow)}
${P}-tag{position:absolute;left:0;bottom:calc(100% + 6px);padding:2px 6px;border-radius:5px;background:var(--aui-workflow-builder-tool-bg);color:var(--aui-workflow-builder-tool);font-size:10px;font-weight:500;line-height:16px;letter-spacing:.5px;text-transform:uppercase;white-space:nowrap}
${P}-tag[data-kind="agent"]{background:var(--aui-workflow-builder-agent-bg);color:var(--aui-workflow-builder-agent)}
${P}-head{display:flex;align-items:center;gap:8px;height:24px;min-width:0}
${P}-tile{flex:none;display:inline-flex;align-items:center;justify-content:center;width:24px;height:24px;border-radius:7px;background:var(--aui-workflow-builder-tool-bg);color:var(--aui-workflow-builder-tool)}
${P}-tile svg{width:14px;height:14px}
${P}-tile[data-kind="agent"]{background:var(--aui-workflow-builder-agent-bg);color:var(--aui-workflow-builder-agent)}
${P}-tile[data-lg]{width:28px;height:28px;margin-right:8px}
${P}-tile[data-lg] svg{width:15px;height:15px}
${P}-title{flex:1;min-width:0;font-weight:500;line-height:20px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
${P}-status{flex:none;display:inline-flex;align-items:center;gap:4px;height:20px;max-width:120px;padding:0 6px;border-radius:5px;background:var(--aui-workflow-builder-chip);color:var(--aui-app-shell-muted);font-size:11px;font-weight:500;line-height:16px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;font-variant-numeric:tabular-nums}
${P}-status[data-tone="run"]{background:var(--aui-workflow-builder-trigger-bg);color:var(--aui-workflow-builder-trigger)}
${P}-desc{display:block;height:18px;padding-left:32px;font-size:12.5px;line-height:18px;color:var(--aui-app-shell-text);white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
${P}-well{display:flex;align-items:center;gap:4px;min-height:36px;box-sizing:border-box;margin:0 -8px;padding:6px 8px;border-radius:7px;background:var(--aui-workflow-builder-well);overflow:hidden;min-width:0}
${P}-port{position:absolute;width:8px;height:8px;box-sizing:border-box;border-radius:50%;border:1px solid var(--aui-workflow-builder-port);background:var(--aui-app-shell-card);transform:translate(-50%,-50%);transition:transform 160ms var(--aui-workflow-builder-ease),border-color 140ms ease}
${P}-port[data-in]{left:50%;top:0}
${P}-port[data-out]{top:100%;cursor:crosshair}
${P}-port[data-out]::before{content:"";position:absolute;inset:-6px;border-radius:50%}
${P}-port[data-out]:hover{transform:translate(-50%,-50%) scale(1.25);border-color:var(--aui-workflow-builder-accent)}
${P}-node[data-snap-target] ${P}-port[data-in]{transform:translate(-50%,-50%) scale(1.5);background:var(--aui-workflow-builder-accent)}
${P}-add{position:absolute;display:inline-flex;align-items:center;justify-content:center;width:28px;height:28px;padding:0;margin:8px 0 0 -14px;border:0;border-radius:50%;background:transparent;cursor:pointer}
${P}-add::before{content:"";position:absolute;left:50%;top:-8px;width:1px;height:10px;background:var(--aui-workflow-builder-edge);pointer-events:none}
${P}-add>span{display:inline-flex;align-items:center;justify-content:center;width:16px;height:16px;border-radius:50%;background:var(--aui-workflow-builder-accent);color:#fff;transition:transform 160ms var(--aui-workflow-builder-ease)}
${P}-add:hover>span{transform:scale(1.12)}
${P}-add svg{width:10px;height:10px;stroke-width:2.4}
${P}-icon{flex:none;display:inline-flex;align-items:center;justify-content:center;width:28px;height:28px;padding:0;border:0;border-radius:6px;background:transparent;cursor:pointer;transition:background 140ms ease}
${P}-icon:hover{background:var(--aui-app-shell-hover)}
${P}-icon svg{width:14px;height:14px}
${P}-palette-head{flex:none;display:flex;align-items:center;justify-content:space-between;height:40px;padding:0 6px 0 14px;font-weight:500}
${P}-palette-item{display:flex;align-items:center;gap:8px;width:100%;min-height:30px;padding:0 8px;border:0;border-radius:6px;background:transparent;text-align:left;cursor:pointer;transition:background 120ms ease}
${P}-palette-item:hover{background:var(--aui-app-shell-hover)}
${P}-palette-icon{flex:none;display:inline-flex;align-items:center;justify-content:center;width:18px;color:var(--aui-workflow-builder-tool)}
${P}-palette-icon svg{width:15px;height:15px}
${P}-palette-text{display:flex;flex-direction:column;min-width:0}
${P}-palette-text small{font-size:12px;line-height:16px;color:var(--aui-app-shell-muted)}
${P}-addlist{flex:1;min-height:0;overflow-y:auto;padding:4px 6px 6px}
${P}-addlist ${P}-palette-item{min-height:44px;align-items:center}
${P}-settings-head{flex:none;display:flex;align-items:center;gap:2px;height:52px;box-sizing:border-box;padding:0 8px 0 12px;border-bottom:.5px solid var(--aui-app-shell-line)}
${P}-settings-title{flex:1;display:flex;flex-direction:column;min-width:0}
${P}-settings-title strong{font-weight:500;line-height:20px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
${P}-settings-title span{font-size:12px;line-height:16px;color:var(--aui-app-shell-muted)}
${P}-settings-body{flex:1;min-height:0;overflow-y:auto;overscroll-behavior:contain;display:flex;flex-direction:column;gap:16px;padding:14px 14px 16px}
${P}-settings-body>*{flex:none;min-width:0}
${P}-section{display:flex;flex-direction:column;min-width:0;gap:10px;padding-top:14px;border-top:.5px solid var(--aui-app-shell-line)}
${P}-section h4{margin:0;font-size:10px;font-weight:500;line-height:16px;letter-spacing:.5px;text-transform:uppercase;color:var(--aui-app-shell-muted)}
${P}-settings .aui-select-clean{--ui-selc-surface:var(--aui-workflow-builder-field)}
${P}{--aui-app-shell-card:var(--bg-2,#fff);--aui-app-shell-muted:var(--fg-muted,#666);--aui-app-shell-text:var(--fg-dim,#555);--aui-app-shell-hover:var(--aui-workflow-builder-chip);--aui-app-shell-line:var(--line-soft,#eee);--aui-app-shell-line-strong:var(--line,#ddd);--aui-app-shell-card-shadow:0 0 0 1px var(--aui-app-shell-line),0 2px 3px #0000000a;--aui-app-shell-shadow:var(--aui-workflow-builder-float);display:flex;align-items:flex-start;min-width:0;font-size:13px;line-height:20px;word-break:keep-all;overflow-wrap:anywhere;isolation:isolate}
${P}-canvas{flex:1;min-width:0;position:relative;overflow:clip;background-image:radial-gradient(circle at 1px 1px,var(--aui-workflow-builder-dot) 0 .7px,transparent 1.05px);background-size:20px 20px}
${P}-node{padding-bottom:10px;scroll-margin-block:110px}
${P}-node [role=alert],${P}-settings [role=alert]{color:var(--aui-workflow-builder-err);margin:0}
${P}-well{font-size:12px;line-height:18px;color:var(--aui-app-shell-text)}
${P}-returns>span{display:flex;gap:5px;align-items:center;font-size:12px;color:var(--aui-workflow-builder-logic)}
${P}-returns svg{flex:none}
${P}-port[data-out]{left:50%;touch-action:none}
${P}-port[data-out]::before{inset:-10px}
${P}-settings,${P}-addmenu{color:inherit;flex-direction:column;min-height:0;border-radius:12px;background:var(--aui-app-shell-card);box-shadow:var(--aui-workflow-builder-float);border:none;padding:0}
${P}-settings:not([data-sheet]){display:flex;position:sticky;top:64px;width:320px;flex:none;max-height:calc(100dvh - 150px);margin:8px}
${P}>dialog[open]{display:flex;position:fixed;margin:auto;width:min(360px, 100% - 16px);max-height:72dvh}
${P}>dialog::backdrop{background:rgb(0 0 0 / .35)}
${P}>dialog[data-sheet]{margin:auto auto 8px;height:min(72dvh,580px)}
${P}-new{position:absolute;right:10px;top:8px;background:var(--aui-app-shell-card);box-shadow:var(--aui-workflow-builder-float);border-radius:8px;display:flex;align-items:center;gap:4px;padding:6px 9px;cursor:pointer}
${P}-palette-item{padding:8px}
@media(pointer:coarse){${P}-icon,${P}-add{width:44px;height:44px}${P}-add{margin-left:-22px}${P}-new{min-height:44px}}
`;
