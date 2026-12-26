import { useId, useState, type CSSProperties } from 'react';
import { ChevronDown, ChevronLeft, ChevronRight } from 'lucide-react';

export type RunPhaseKind = 'trigger' | 'lookup' | 'agent' | 'approval' | 'action' | 'wait' | 'record';
export type RunTime = string | number | Date;
export interface RunPhase { id: string; kind: RunPhaseKind; title: string; start: RunTime; end?: RunTime; status?: 'done' | 'running' | 'needs-you' | 'failed'; note?: string }
export interface WorkflowRun { id: string; label: string; subject?: string; scheduled?: RunTime; until?: RunTime; phases: RunPhase[] }
export type RunState = 'needs-you' | 'failed' | 'running' | 'scheduled' | 'done';
export interface WorkflowRunTimelineLabels {
  kinds: Record<RunPhaseKind, string>;
  states: Record<RunState, string>;
  summary: (total: number, needs: number, failed: number) => string;
  earlier: string; later: string; open: string; now: string; phases: string; runs: string; empty: string; loading: string; retry: string;
  duration: (ms: number) => string;
}
const defaultLabels: WorkflowRunTimelineLabels = {
  kinds: { trigger: '시작', lookup: '조회', agent: '에이전트', approval: '승인', action: '실행', wait: '대기', record: '기록' },
  states: { 'needs-you': '확인 필요', failed: '실패', running: '실행 중', scheduled: '예정', done: '완료' },
  summary: (total, needs, failed) => [`실행 ${total}건`, needs ? `확인 필요 ${needs}` : '', failed ? `실패 ${failed}` : ''].filter(Boolean).join(' · '),
  earlier: '이전 기간', later: '다음 기간', open: '실행 열기', now: '지금', phases: '단계 종류', runs: '실행 목록', empty: '이 기간에는 실행이 없어요', loading: '실행 기록을 불러오는 중', retry: '다시 시도',
  duration: (ms) => {
    const seconds = Math.max(0, Math.round(ms / 1000));
    if (seconds < 60) return `${seconds}초`;
    if (seconds < 3600) return `${Math.floor(seconds / 60)}분`;
    if (seconds < 86_400) return `${Math.floor(seconds / 3600)}시간 ${Math.floor((seconds % 3600) / 60)}분`;
    return `${Math.floor(seconds / 86_400)}일 ${Math.floor((seconds % 86_400) / 3600)}시간`;
  },
};

export interface WorkflowRunTimelineProps {
  runs: WorkflowRun[];
  from?: RunTime;
  to?: RunTime;
  now?: RunTime;
  onShift?: (direction: -1 | 1) => void;
  onOpen?: (id: string) => void;
  maxHeight?: number | string;
  title?: string;
  frame?: boolean;
  loading?: boolean;
  error?: string;
  onRetry?: () => void;
  labels?: Partial<Omit<WorkflowRunTimelineLabels, 'kinds'>> & { kinds?: Partial<Record<RunPhaseKind, string>> };
  className?: string;
  style?: CSSProperties;
}

const stamp = (value: RunTime | undefined) => {
  if (value === undefined || value === '') return NaN;
  return value instanceof Date ? value.getTime() : new Date(value).getTime();
};
export function runState(run: WorkflowRun, now: number): RunState {
  if (run.phases.some((phase) => phase.status === 'needs-you')) return 'needs-you';
  if (run.phases.some((phase) => phase.status === 'failed')) return 'failed';
  if (run.phases.some((phase) => phase.status === 'running')) return 'running';
  if (!run.phases.length || stamp(run.scheduled) > now) return 'scheduled';
  return 'done';
}
export function runBounds(run: WorkflowRun, now: number) {
  const starts = run.phases.map((phase) => stamp(phase.start)).filter(Number.isFinite);
  const scheduled = stamp(run.scheduled);
  const start = starts.length ? Math.min(...starts) : scheduled;
  const ends = run.phases.map((phase) => Number.isFinite(stamp(phase.end)) ? stamp(phase.end) : phase.status === 'running' || phase.status === 'needs-you' ? now : stamp(phase.start)).filter(Number.isFinite);
  const end = ends.length ? Math.max(...ends) : scheduled;
  return { start, end, until: Math.max(end, stamp(run.until) || end) };
}
const tone: Record<RunState, string> = { 'needs-you': 'warn', failed: 'err', running: 'accent', scheduled: 'muted', done: 'ok' };
const two = (value: number) => String(value).padStart(2, '0');
export function runTicks(from: number, to: number, most = 5): number[] {
  const steps = [1, 5, 10, 15, 30, 60, 120, 180, 360, 720, 1440, 2880, 10080].map((minutes) => minutes * 60_000);
  const step = steps.find((value) => (to - from) / value <= most) ?? steps[steps.length - 1];
  const offset = new Date(from).getTimezoneOffset() * 60_000;
  const ticks: number[] = [];
  for (let time = Math.ceil((from - offset) / step) * step + offset; time <= to; time += step) ticks.push(time);
  return ticks;
}
const clockTime = (time: number) => { const date = new Date(time); return `${date.getHours()}:${two(date.getMinutes())}`; };
const fullTime = (time: number) => { const date = new Date(time); return `${date.getMonth() + 1}/${date.getDate()} ${clockTime(time)}`; };

function StateView({ loading, error, empty, onRetry, loadingLabel, retryLabel }: { loading?: boolean; error?: string; empty: string; onRetry?: () => void; loadingLabel: string; retryLabel: string }) {
  if (loading) return <div className="aui-workflow-run-timeline-state" role="status">{loadingLabel}</div>;
  if (error) return <div className="aui-workflow-run-timeline-state" role="alert">
    <span className="aui-workflow-run-timeline-status" data-tone="err"><i className="aui-workflow-run-timeline-dot" aria-hidden="true" />{error}</span>
    {onRetry && <button type="button" className="aui-workflow-run-timeline-btn" onClick={onRetry}>{retryLabel}</button>}
  </div>;
  return <div className="aui-workflow-run-timeline-state">{empty}</div>;
}

export function WorkflowRunTimeline({ runs, from, to, now, onShift, onOpen, maxHeight = 480, title = '실행 기록', frame = true, loading, error, onRetry, labels: overrides, className = '', style }: WorkflowRunTimelineProps) {
  const labels: WorkflowRunTimelineLabels = { ...defaultLabels, ...overrides, kinds: { ...defaultLabels.kinds, ...overrides?.kinds } };
  const id = useId();
  const [open, setOpen] = useState<string | null>(null);
  const current = Number.isFinite(stamp(now)) ? stamp(now) : Date.now();
  const bounds = runs.map((run) => ({ run, ...runBounds(run, current) })).filter((entry) => Number.isFinite(entry.start));
  const lower = Number.isFinite(stamp(from)) ? stamp(from) : bounds.length ? Math.min(...bounds.map((entry) => entry.start)) : current - 3_600_000;
  const upper = Math.max(lower + 60_000, Number.isFinite(stamp(to)) ? stamp(to) : Math.max(current, ...bounds.map((entry) => entry.until)));
  const shown = bounds.filter((entry) => entry.until >= lower && entry.start <= upper);
  const at = (time: number) => ((Math.min(upper, Math.max(lower, time)) - lower) / (upper - lower)) * 100;
  const range = upper - lower;
  const ticks = runTicks(lower, upper).filter((time) => at(time) <= 92);
  const states = shown.map((entry) => runState(entry.run, current));
  const kinds = [...new Set(shown.flatMap((entry) => entry.run.phases.map((phase) => phase.kind)))];

  return <section className={`aui-workflow-run-timeline ${frame ? 'aui-workflow-run-timeline-frame' : ''} ${className}`} style={style} aria-labelledby={`${id}-title`}>
    <style>{styles}</style>
    <header className="aui-workflow-run-timeline-head">
      <h3 id={`${id}-title`} className="aui-workflow-run-timeline-title" dir="auto">{title}</h3>
      {!loading && !error && <span className="aui-workflow-run-timeline-muted">{labels.summary(shown.length, states.filter((state) => state === 'needs-you').length, states.filter((state) => state === 'failed').length)}</span>}
      <span className="aui-workflow-run-timeline-spacer" />
      <span className="aui-workflow-run-timeline-range">
        {onShift && <button type="button" className="aui-workflow-run-timeline-btn" data-quiet="" aria-label={labels.earlier} onClick={() => onShift(-1)}><ChevronLeft size={15} aria-hidden="true" /></button>}
        <span className="aui-workflow-run-timeline-muted">{fullTime(lower)} – {fullTime(upper)}</span>
        {onShift && <button type="button" className="aui-workflow-run-timeline-btn" data-quiet="" aria-label={labels.later} onClick={() => onShift(1)}><ChevronRight size={15} aria-hidden="true" /></button>}
      </span>
    </header>
    {loading || error || !shown.length ? <StateView loading={loading} error={error} empty={labels.empty} onRetry={onRetry} loadingLabel={labels.loading} retryLabel={labels.retry} /> : <>
      <div className="aui-workflow-run-timeline-axis" aria-hidden="true"><span /><span>{ticks.map((time) => <span key={time} style={{ left: `${at(time)}%` }}>{range > 86_400_000 ? fullTime(time) : clockTime(time)}</span>)}</span></div>
      <ul className="aui-workflow-run-timeline-runs" aria-label={labels.runs} style={{ maxHeight }}>{shown.map((entry, index) => {
        const { run } = entry;
        const state = states[index];
        const expanded = open === run.id;
        return <li key={run.id}>
          <button type="button" className="aui-workflow-run-timeline-run" aria-expanded={expanded} onClick={() => setOpen(expanded ? null : run.id)}
            aria-label={`${run.label}${run.subject ? `, ${run.subject}` : ''} – ${labels.states[state]}, ${fullTime(entry.start)}`}>
            <span className="aui-workflow-run-timeline-name">
              <span className="aui-workflow-run-timeline-label" title={`${run.label} ${run.subject ?? ''}`} dir="auto"><b>{run.label}</b> {run.subject}</span>
              <span className="aui-workflow-run-timeline-status" data-tone={tone[state]}><i className="aui-workflow-run-timeline-dot" aria-hidden="true" />{labels.states[state]}<ChevronDown className="aui-workflow-run-timeline-chevron" size={12} aria-hidden="true" /></span>
            </span>
            <span className="aui-workflow-run-timeline-track" data-state={state}>
              {entry.until > entry.end && <i className="aui-workflow-run-timeline-planned" style={{ left: `${at(entry.end)}%`, width: `${at(entry.until) - at(entry.end)}%` }} />}
              {run.phases.map((phase) => {
                const start = stamp(phase.start);
                const end = Number.isFinite(stamp(phase.end)) ? stamp(phase.end) : phase.status === 'running' || phase.status === 'needs-you' ? current : start;
                return <i key={phase.id} className="aui-workflow-run-timeline-phase" data-kind={phase.kind} data-status={phase.status} title={`${phase.title} · ${labels.duration(end - start)}`} style={{ left: `min(${at(start)}%, calc(100% - 3px))`, width: `max(3px, ${at(end) - at(start)}%)` }} />;
              })}
              {state === 'scheduled' && <i className="aui-workflow-run-timeline-planned" data-scheduled="" style={{ left: `min(${at(entry.start)}%, calc(100% - 12px))`, width: 12 }} />}
              {current >= lower && current <= upper && <i className="aui-workflow-run-timeline-now" style={{ left: `${at(current)}%` }} />}
            </span>
          </button>
          {expanded && <div className="aui-workflow-run-timeline-detail">
            {run.phases.length > 0 && <ol>{run.phases.map((phase) => {
              const start = stamp(phase.start);
              const end = Number.isFinite(stamp(phase.end)) ? stamp(phase.end) : phase.status === 'running' || phase.status === 'needs-you' ? current : start;
              return <li key={phase.id}>
                <i className="aui-workflow-run-timeline-key" data-kind={phase.kind} aria-hidden="true" />
                <span className="aui-workflow-run-timeline-phasebody"><span dir="auto">{phase.title}</span><span className="aui-workflow-run-timeline-muted">{labels.kinds[phase.kind]} · {fullTime(start)}{phase.note ? ` · ${phase.note}` : ''}</span></span>
                {phase.status && phase.status !== 'done' && <span className="aui-workflow-run-timeline-status" data-tone={phase.status === 'failed' ? 'err' : phase.status === 'running' ? 'accent' : 'warn'}><i className="aui-workflow-run-timeline-dot" aria-hidden="true" />{labels.states[phase.status]}</span>}
                <span className="aui-workflow-run-timeline-muted">{labels.duration(end - start)}</span>
              </li>;
            })}</ol>}
            {state === 'scheduled' && <p className="aui-workflow-run-timeline-muted">{labels.states.scheduled} · {fullTime(entry.start)}</p>}
            {onOpen && <button type="button" className="aui-workflow-run-timeline-btn" onClick={() => onOpen(run.id)}>{labels.open}</button>}
          </div>}
        </li>;
      })}</ul>
      <ul className="aui-workflow-run-timeline-legend" aria-label={labels.phases}>{kinds.map((kind) => <li key={kind}><i className="aui-workflow-run-timeline-key" data-kind={kind} aria-hidden="true" />{labels.kinds[kind]}</li>)}</ul>
    </>}
  </section>;
}

const styles = `
.aui-workflow-run-timeline{--x-bg:var(--aui-bg-1,#ffffff);--x-bg2:var(--aui-bg-2,#f6f6f7);--x-bg3:var(--aui-bg-3,#ececee);--x-fg:var(--aui-fg,#18181b);--x-dim:var(--aui-fg-dim,#45454d);--x-muted:var(--aui-fg-muted,#6b6b74);--x-faint:var(--aui-fg-faint,#a1a1aa);--x-line:var(--aui-line,#e7e7ea);--x-soft:var(--aui-line-soft,#f0f0f2);--x-accent:var(--aui-accent,#2f63d8);--x-asoft:var(--aui-accent-soft,#e9effc);--x-ok:var(--aui-ok,#15803d);--x-warn:var(--aui-warn,#a4550a);--x-err:var(--aui-err,#c92a2a);--x-info:var(--aui-info,#0369a1);--x-primary:var(--aui-primary,#18181b);--x-onprimary:var(--aui-primary-fg,#ffffff);--x-r-sm:var(--aui-r-sm,6px);--x-r:var(--aui-r-md,8px);--x-r-lg:var(--aui-r-lg,10px);--x-pad:14px;container-type:inline-size;box-sizing:border-box;width:100%;min-width:0;color:var(--x-fg);font:400 13px/1.5 var(--aui-font-sans,var(--aui-font,Inter,-apple-system,BlinkMacSystemFont,"Apple SD Gothic Neo","Noto Sans KR","Segoe UI",sans-serif));word-break:keep-all;overflow-wrap:anywhere;text-align:start}
:where(.dark,[data-theme="dark"]) .aui-workflow-run-timeline{--x-bg:var(--aui-bg-1,#17181b);--x-bg2:var(--aui-bg-2,#1f2024);--x-bg3:var(--aui-bg-3,#2a2b30);--x-fg:var(--aui-fg,#f4f4f5);--x-dim:var(--aui-fg-dim,#cbcbd1);--x-muted:var(--aui-fg-muted,#9c9ca5);--x-faint:var(--aui-fg-faint,#6c6c75);--x-line:var(--aui-line,#2c2d33);--x-soft:var(--aui-line-soft,#242529);--x-accent:var(--aui-accent,#83a9ff);--x-asoft:var(--aui-accent-soft,#1f2b47);--x-ok:var(--aui-ok,#4ade80);--x-warn:var(--aui-warn,#f5b544);--x-err:var(--aui-err,#f87171);--x-info:var(--aui-info,#4cc4f1);--x-primary:var(--aui-primary,#f4f4f5);--x-onprimary:var(--aui-primary-fg,#18181b);}
.aui-workflow-run-timeline *,.aui-workflow-run-timeline *::before,.aui-workflow-run-timeline *::after{box-sizing:border-box}
.aui-workflow-run-timeline:not(.aui-workflow-run-timeline-frame){--x-pad:0px}
.aui-workflow-run-timeline-frame{background:var(--x-bg);border:1px solid var(--x-line);border-radius:var(--x-r-lg)}
.aui-workflow-run-timeline-head{display:flex;flex-wrap:wrap;align-items:center;gap:6px 10px;padding:10px var(--x-pad);min-width:0}
.aui-workflow-run-timeline-title{margin:0;font-size:14px;line-height:20px;font-weight:600;min-width:0}
.aui-workflow-run-timeline-spacer{flex:1 1 auto}
.aui-workflow-run-timeline ul,.aui-workflow-run-timeline ol{list-style:none;margin:0;padding:0}
.aui-workflow-run-timeline p,.aui-workflow-run-timeline h3,.aui-workflow-run-timeline h4,.aui-workflow-run-timeline dl,.aui-workflow-run-timeline dd{margin:0}
.aui-workflow-run-timeline button{font:inherit;color:inherit;letter-spacing:inherit;background:none;border:0;padding:0;margin:0;cursor:pointer;text-align:start;word-break:inherit;overflow-wrap:inherit}
.aui-workflow-run-timeline a{color:var(--x-accent);text-underline-offset:2px}
.aui-workflow-run-timeline .aui-workflow-run-timeline-btn{display:inline-flex;align-items:center;justify-content:center;gap:5px;min-height:30px;min-width:30px;padding:4px 10px;border:1px solid var(--x-line);border-radius:var(--x-r);background:var(--x-bg);color:var(--x-fg);font-size:12.5px;line-height:18px;text-decoration:none;text-align:center}
.aui-workflow-run-timeline .aui-workflow-run-timeline-btn:hover{background:var(--x-bg2)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-btn[data-primary]{background:var(--x-primary);border-color:var(--x-primary);color:var(--x-onprimary)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-btn[data-quiet]{border-color:transparent;background:transparent;color:var(--x-muted)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-btn[data-quiet]:hover{color:var(--x-fg);background:var(--x-bg2)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-btn[data-danger]{color:var(--x-err)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-btn:disabled{opacity:.45;cursor:default}
.aui-workflow-run-timeline :focus-visible{outline:2px solid var(--aui-focus,var(--x-accent));outline-offset:1px}
.aui-workflow-run-timeline-status{display:inline-flex;align-items:center;gap:5px;font-size:12px;line-height:18px;color:var(--x-muted);min-width:0}
.aui-workflow-run-timeline-dot{display:inline-block;flex:none;width:6px;height:6px;border-radius:50%;background:var(--x-faint)}
.aui-workflow-run-timeline [data-tone="ok"]>.aui-workflow-run-timeline-dot{background:var(--x-ok)}
.aui-workflow-run-timeline [data-tone="warn"]>.aui-workflow-run-timeline-dot{background:var(--x-warn)}
.aui-workflow-run-timeline [data-tone="err"]>.aui-workflow-run-timeline-dot{background:var(--x-err)}
.aui-workflow-run-timeline [data-tone="info"]>.aui-workflow-run-timeline-dot{background:var(--x-info)}
.aui-workflow-run-timeline [data-tone="accent"]>.aui-workflow-run-timeline-dot{background:var(--x-accent)}
.aui-workflow-run-timeline-muted{color:var(--x-muted);font-size:12px}
.aui-workflow-run-timeline-state{display:flex;flex-direction:column;align-items:center;gap:10px;padding:28px var(--x-pad);text-align:center;color:var(--x-muted)}
.aui-workflow-run-timeline-sr{position:absolute;width:1px;height:1px;margin:-1px;padding:0;overflow:hidden;clip-path:inset(50%);white-space:nowrap;border:0}
@media (pointer:coarse){.aui-workflow-run-timeline .aui-workflow-run-timeline-btn{min-height:44px;min-width:44px}.aui-workflow-run-timeline a{display:inline-flex;align-items:center;min-height:44px;min-width:44px}.aui-workflow-run-timeline input,.aui-workflow-run-timeline textarea,.aui-workflow-run-timeline select{font-size:16px;min-height:44px}}
@media (prefers-reduced-motion:reduce){.aui-workflow-run-timeline *,.aui-workflow-run-timeline *::before,.aui-workflow-run-timeline *::after{transition:none!important;animation:none!important;scroll-behavior:auto!important}}
.aui-workflow-run-timeline-head{border-bottom:1px solid var(--x-soft)}
.aui-workflow-run-timeline-range{display:inline-flex;align-items:center;gap:2px;font-variant-numeric:tabular-nums}
.aui-workflow-run-timeline-axis,.aui-workflow-run-timeline .aui-workflow-run-timeline-run{display:grid;grid-template-columns:minmax(0,220px) minmax(0,1fr);gap:12px}
.aui-workflow-run-timeline-axis{padding:0 var(--x-pad)}
.aui-workflow-run-timeline-axis>span:last-child{position:relative;display:block;height:22px;overflow:hidden;font-size:10.5px;color:var(--x-muted);font-variant-numeric:tabular-nums}
.aui-workflow-run-timeline-axis>span:last-child>span{position:absolute;top:4px;white-space:nowrap}
.aui-workflow-run-timeline-runs{overflow-y:auto;overflow-x:hidden}
.aui-workflow-run-timeline-runs>li{border-top:1px solid var(--x-soft)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-run{width:100%;align-items:center;min-height:46px;padding:4px var(--x-pad)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-run:hover,.aui-workflow-run-timeline .aui-workflow-run-timeline-run[aria-expanded="true"]{background:var(--x-bg2)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-run:focus-visible{outline-offset:-2px}
.aui-workflow-run-timeline-name{display:flex;flex-direction:column;min-width:0}
.aui-workflow-run-timeline-label{overflow:hidden;white-space:nowrap;text-overflow:ellipsis;font-size:12.5px;color:var(--x-dim)}
.aui-workflow-run-timeline-label b{font-weight:600;color:var(--x-fg)}
.aui-workflow-run-timeline-chevron{flex:none;transition:transform .18s ease}
.aui-workflow-run-timeline [aria-expanded="true"] .aui-workflow-run-timeline-chevron{transform:rotate(180deg)}
.aui-workflow-run-timeline-track{position:relative;display:block;height:14px;border-radius:4px;overflow:hidden;background:var(--x-bg2)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-run:hover .aui-workflow-run-timeline-track,.aui-workflow-run-timeline .aui-workflow-run-timeline-run[aria-expanded="true"] .aui-workflow-run-timeline-track{background:var(--x-bg3)}
.aui-workflow-run-timeline-phase{position:absolute;top:2px;bottom:2px;border-radius:2px;background:var(--x-muted)}
.aui-workflow-run-timeline [data-kind="trigger"]{--x-kind:var(--x-muted)}
.aui-workflow-run-timeline [data-kind="lookup"]{--x-kind:var(--x-info)}
.aui-workflow-run-timeline [data-kind="agent"]{--x-kind:var(--x-accent)}
.aui-workflow-run-timeline [data-kind="approval"]{--x-kind:var(--x-warn)}
.aui-workflow-run-timeline [data-kind="action"]{--x-kind:var(--x-ok)}
.aui-workflow-run-timeline [data-kind="wait"]{--x-kind:var(--x-faint)}
.aui-workflow-run-timeline [data-kind="record"]{--x-kind:var(--x-dim)}
.aui-workflow-run-timeline-phase[data-kind],.aui-workflow-run-timeline-key[data-kind]{background:var(--x-kind)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-phase[data-status="needs-you"]{background:color-mix(in srgb,var(--x-warn) 20%,var(--x-bg));border:1px dashed var(--x-warn)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-phase[data-status="failed"]{background:var(--x-err)}
.aui-workflow-run-timeline-planned{position:absolute;top:6px;height:2px;border-top:2px dotted var(--x-faint)}
.aui-workflow-run-timeline-planned[data-scheduled]{top:2px;bottom:2px;height:auto;border:1px dashed var(--x-faint);border-radius:2px}
.aui-workflow-run-timeline-now{position:absolute;top:0;bottom:0;width:1px;background:var(--x-err)}
.aui-workflow-run-timeline-detail{padding:4px var(--x-pad) 12px}
.aui-workflow-run-timeline-detail ol li{display:flex;align-items:center;gap:8px;padding:5px 0;border-bottom:1px solid var(--x-soft);font-size:12.5px}
.aui-workflow-run-timeline-detail>button{margin-top:8px}
.aui-workflow-run-timeline-phasebody{display:flex;flex:1 1 auto;flex-direction:column;min-width:0}
.aui-workflow-run-timeline-key{display:inline-block;flex:none;width:8px;height:8px;border-radius:2px}
.aui-workflow-run-timeline ul.aui-workflow-run-timeline-legend{display:flex;flex-wrap:wrap;gap:4px 14px;padding:8px var(--x-pad);border-top:1px solid var(--x-soft);font-size:11.5px;color:var(--x-muted)}
.aui-workflow-run-timeline-legend li{display:inline-flex;align-items:center;gap:5px}
@container (max-width:560px){
.aui-workflow-run-timeline-axis,.aui-workflow-run-timeline .aui-workflow-run-timeline-run{grid-template-columns:minmax(0,1fr)}
.aui-workflow-run-timeline .aui-workflow-run-timeline-run{gap:4px;padding-block:8px}
.aui-workflow-run-timeline-axis>span:first-child{display:none}
.aui-workflow-run-timeline-axis>span:last-child>span:nth-child(even){display:none}
.aui-workflow-run-timeline-name{flex-direction:row;justify-content:space-between;gap:8px;align-items:center}
.aui-workflow-run-timeline-name>.aui-workflow-run-timeline-status{flex:none}
.aui-workflow-run-timeline-detail ol li{flex-wrap:wrap}
.aui-workflow-run-timeline-phasebody{flex-basis:calc(100% - 24px)}
}
.aui-workflow-run-timeline-demo{width:100%;max-width:860px;min-width:0}
`;

const t = (time: string) => `2026-12-22T${time}`;
const demoRuns: WorkflowRun[] = [
  { id: 'r1', label: '#1283', subject: '야간 배포 점검', phases: [{ id: 'a', kind: 'trigger', title: '03:00 예약', start: t('08:00'), end: t('08:02') }, { id: 'b', kind: 'agent', title: '로그 분석', start: t('08:02'), end: t('08:40') }, { id: 'c', kind: 'approval', title: '롤백 여부 승인', start: t('08:40'), status: 'needs-you', note: '오류 3건' }] },
  { id: 'r2', label: '#1284', subject: '릴레이 E2E', phases: [{ id: 'a', kind: 'trigger', title: '머지 감지', start: t('09:10'), end: t('09:11') }, { id: 'b', kind: 'action', title: '시나리오 실행', start: t('09:11'), end: t('09:50') }, { id: 'c', kind: 'record', title: '결과 기록', start: t('09:50'), end: t('09:52') }] },
  { id: 'r3', label: '#1285', subject: '메모리 정리', phases: [{ id: 'a', kind: 'lookup', title: '파편 조회', start: t('10:00'), end: t('10:20') }, { id: 'b', kind: 'action', title: '중복 병합', start: t('10:20'), end: t('10:26'), status: 'failed', note: '권한 오류' }] },
  { id: 'r4', label: '#1286', subject: '이슈 분류', until: t('12:30'), phases: [{ id: 'a', kind: 'agent', title: '열린 이슈 확인', start: t('10:45'), status: 'running' }] },
  { id: 'r5', label: '#1287', subject: '주간 보고', scheduled: t('12:00'), phases: [] },
];

export type WorkflowRunTimelineDemoState = 'default' | 'read-only' | 'empty' | 'error' | 'long';
export function WorkflowRunTimelineDemo({ state = 'default' }: { state?: WorkflowRunTimelineDemoState }) {
  const [log, setLog] = useState('');
  const wired = state !== 'read-only';
  return <div className="aui-workflow-run-timeline-demo">
    <WorkflowRunTimeline now={t('11:15')} from={t('08:00')} to={t('13:00')}
      title={state === 'long' ? '머지 뒤 자동 검증과 배포 승인, 운영 반영 결과 기록까지 이어지는 아주 긴 루틴 이름' : '루틴 실행'}
      runs={state === 'empty' ? [] : state === 'long' ? [{ id: 'l', label: '#1283-retry-20261222-verification', subject: 'agentdesk/release/workspaces/agentdesk/very-long-subject-without-any-spaces-at-all', phases: [{ id: 'a', kind: 'approval', title: '운영 배포를 지금 진행할지, 다음 배포 창까지 기다릴지 결정해 주세요', start: t('08:00'), status: 'needs-you', note: 'https://github.com/itismyfield/AgentDesk/pull/9966#discussion_r_very_long_identifier' }] }, ...demoRuns, ...Array.from({ length: 12 }, (_, index) => ({ id: `x${index}`, label: `#${1290 + index}`, subject: '정기 점검', phases: [{ id: 'a', kind: 'action' as const, title: '점검', start: t('09:00'), end: t('09:30') }] }))] : demoRuns}
      error={state === 'error' ? '실행 기록을 읽지 못했어요 (503)' : undefined} onRetry={state === 'error' ? () => setLog('다시 시도') : undefined}
      onShift={wired ? (direction) => setLog(direction < 0 ? '이전 기간' : '다음 기간') : undefined} onOpen={wired ? (run) => setLog(`실행 열기: ${run}`) : undefined} />
    {log && <p role="status">{log}</p>}
  </div>;
}
