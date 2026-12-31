import type { DatabaseSync } from 'node:sqlite'
import { absent, handed, running } from './fillers.ts'
import type { SpeechDecision } from './player.ts'

export interface Target { agentId: string; channelId: string; parentId?: string }
export type Speech = 'notice' | 'reply' | 'result' | 'progress'
export type Api = (path: string, init: RequestInit, before?: () => void) => Promise<Response>
export type Read = <T>(path: string, body?: object) => Promise<T>
export type State = 'judging' | 'asking' | 'waiting' | 'held' | 'sending' | 'sent' | 'running' | 'done' | 'failed'
export interface Agent { id: string; name?: string; name_ko?: string | null }
interface Input { agent: string; origin: string; channels?: string[] }
interface Outcome {
  state: State; turn?: string; result?: string
  terminal?: { status?: string; answer_absence_reason?: string }
}
export type Receipts = Map<Job, Outcome>
export interface Decision { ok: boolean; publication?: string; forum_thread_id?: string; forum_id?: string; delivery?: string | null; delivery_detail?: string | null }
export interface Job extends Input, Outcome {
  ref: string; to: string; request?: string; name?: string; content: string; direct?: boolean; choices?: Agent[]
  message?: string; decision?: (action?: 'close') => Promise<Decision | null>; deferred?: boolean; halted?: boolean; quiet?: boolean; told: 'no' | 'queued' | 'part' | 'full'
}
export type Task = Pick<Job, 'state' | 'name' | 'result' | 'terminal'> & { to?: string; heard?: boolean }
export interface Answering { asked: string[]; uncertain?: string; play?: { signal: AbortSignal; cut(): void } }
type Watcher = { mailbox_active_user_msg_id?: string; relay_health?: { channel_id: string; active_turn: string } }
type Transcript = { turn_id: string; channel_id: string; dispatch_id?: string; parent_turn_id?: string }
type Result = {
  ok: boolean; contract: string; origin_id: string; channel_id: string; agent_id: string; turn_id: string; consumption: string
  terminal?: { outcome: string; status: string; confirmed_at: string; answer_absence_reason?: string; final_answer_text?: string; summary?: string; final_answer_boundary?: { turn_id: string } }
}

export const snowflake = (id: unknown): id is string =>
  typeof id === 'string' && /^[1-9]\d{14,18}$/.test(id) && BigInt(id) < 8_000_000_000_000_000_000n
const agentPath = (id: string) => '/api/agents/' + encodeURIComponent(id)
export const inputOf = (channel: string, message: string) => `dlg:discord:${channel}:${message}#delivered`
export const brief = (request = '', to = '') => {
  const text = request.replace(new RegExp(`^${escaped(to)}(?:한테|에게|께)\\s+`), '').replace(/[\s.!?]+$/, '')
  return text.length > 60 ? text.slice(0, 60) + '…' : text
}

export const self = '나'
export const later = '앞 일이 끝나면 이어서 맡길게.'
export const dropped = '기다리던 일은 보내지 않고 닫았어.'
const held = (to: string, name = '일') => (to === self ? '내가 맡은 ' : to ? `${to}한테 맡긴 ` : '맡기려던 ') + name

function aloud(text: string, to: string) {
  const own = !to || to === self
  return text.replace(/\[([^\]\n]+)\]\([^)\n]*\)/g, '$1').replace(/^\s*(?:[-*+•]|#{1,6}|>)\s+/gm, '')
    .replace(/[*`#|]|\p{Extended_Pictographic}|\uFE0F/gu, '')
    .replace(/(?<=\d)[ \t]*~[ \t]*(?=\d)/g, '에서 ').replace(/~/g, '')
    .replace(/(?<![\p{L}\p{N}])(?:제|저의|내|나의)(?=\s+(?:추정|추측|생각|판단|의견|짐작|해석|결론|예상|계산))/gu, own ? '내' : to + '의')
    .replace(/(?<![\p{L}\p{N}])(?:제가|내가)(?=\s)/gu, own ? '내가' : to + (batchim(to) ? '이' : '가'))
    .replace(/(?<![\p{L}\p{N}])저는(?=\s)/gu, own ? '나는' : to + (batchim(to) ? '은' : '는'))
}
const batchim = (name: string) => {
  const code = name.charCodeAt(name.length - 1) - 0xAC00
  return code >= 0 && code < 11172 && code % 28 > 0
}

const lead = /^(?:(?:내가 맡은|.+?한테 맡긴|맡기려던) [가-힣 ]+ (?:끝났어|실패했어|일부 완료됐어)|일부 완료됐어)\.(?: |$)(?:.+, 하고 부탁한 일이야\.$)?/
export const unled = (text: string) => text.replace(lead, '')

const awaitingRecord = (end: Outcome) => end.state === 'sent' && end.terminal?.answer_absence_reason === 'record_missing'
const partial = (end: Outcome) => end.state === 'done' && end.terminal?.status === 'partial'
const verdict = (end: Outcome) => partial(end) ? '일부 완료됐어' : end.state === 'done' ? '끝났어' : '실패했어'
const noAnswer = (end: Outcome) => partial(end) ? '확인된 답은 없어.' : '남긴 답은 없어.'

export function report(job: Task) {
  const { state, to = '', name, result } = job
  const anonymous = !to && name === undefined
  if (anonymous && job.terminal?.answer_absence_reason === 'no_reply') return ''
  const subject = anonymous ? '' : held(to, name || (state === 'failed' ? '일은' : '일이')) + ' '
  if (awaitingRecord(job)) return subject + '끝났는데 답을 아직 못 받았어.'
  const sentences = new Intl.Segmenter('ko', { granularity: 'sentence' }).segment(aloud(result ?? '', to).slice(0, 400))
  const text = Array.from(sentences, s => s.segment).slice(0, 2).join('').trim()
  if (anonymous && !partial(job)) return state === 'done' ? text : ''
  return `${subject}${verdict(job)}. ${text || (state === 'failed' ? '' : noAnswer(job))}`.trimEnd()
}

export function statusText(tasks: Task[]) {
  const last = tasks.at(-1)
  if (!last) return absent
  const current = tasks.findLast(task => task.state === 'running' && task.to !== undefined)
  if (current?.name) return `${current.name}${batchim(current.name) ? '은' : '는'} 아직 하는 중이야.`
  if (tasks.some(task => task.state === 'running')) return running
  if (last.state === 'waiting') return '아직 시작한 건 확인 못 했어. 결정 글을 봐 줘.'
  if (last.state === 'held') return later
  if (last.state === 'judging') return '아직 맡기기 전이야. 바로 맡겨도 되는 일인지 보고 있어.'
  if (awaitingRecord(last) || partial(last)) return last.result ?? report(last)
  return last.state === 'done' || last.state === 'failed' ? report(last) : handed
}

export async function outcome(read: Read, { agent, origin, channels }: Input, resolve?: (id: string) => void): Promise<Outcome | undefined> {
  const r = await read<Result>(agentPath(agent) + '/input-result?origin_id=' + encodeURIComponent(origin))
  if (!r?.ok || r.contract !== 'input-result-v1' || r.origin_id !== origin || !r.agent_id || r.agent_id === 'auto' ||
      (agent !== 'auto' && r.agent_id !== agent) || (channels && !channels.includes(r.channel_id))) return
  if (agent === 'auto' && (r.consumption === 'accepted' || r.consumption === 'consumed')) resolve?.(r.agent_id)
  if (r.consumption === 'accepted') return { state: 'sent' }
  if (r.consumption !== 'consumed') return
  const t = r.terminal, turn = r.turn_id
  if (!t) return { state: 'running', turn }
  if (t.answer_absence_reason === 'record_missing' && Date.now() - Date.parse(t.confirmed_at) < 120_000)
    return { state: 'sent', turn, terminal: { answer_absence_reason: t.answer_absence_reason } }
  const terminal = { status: t.status, answer_absence_reason: t.answer_absence_reason }
  if (t.outcome === 'cancelled' || t.status === 'cancelled') return { state: 'failed', turn, terminal, result: '중간에 멈췄어.' }
  if (t.outcome !== 'completed' || t.status === 'failed') return { state: 'failed', turn, terminal }
  const text = turn && t.final_answer_boundary?.turn_id === turn ? t.summary?.trim() || t.final_answer_text?.trim() : ''
  return { state: 'done', turn, terminal, result: text?.slice(0, 1200) }
}

export function pendingRequests(db: DatabaseSync, live = 'none') {
  return db.prepare(`SELECT ref,room,agent,content,CASE state WHEN 'posted' THEN 'decision:'||decision WHEN 'accepted' THEN ref END AS origin
    FROM recent_voice_requests WHERE room IS NOT NULL AND state IN ('posted','accepted','held','judging') AND created>voice_now()-86400
    AND substr(ref,1,length(?))<>?`).all(live, live) as { ref: string; room: string; agent: string; content: string; origin: string | null }[]
}

export async function leftover(db: DatabaseSync, read: Read, live: string, bound: string, card: (room: string, ref: string, title: string, text: string) => Promise<void>) {
  const pending = pendingRequests(db, live)
  let open = pending.length
  for (const { ref, room, agent, content, origin } of pending) {
    try {
      const end: Outcome | undefined = origin ? await outcome(read, { agent, origin }) : { state: 'failed', result: '통화가 끝나서 보내지 않았어.' }
      if (end?.state !== 'done' && end?.state !== 'failed') continue
      const list = await read<{ agents: Agent[] } | null>('/api/agents')
      const to = agent === 'auto' ? '' : label(list?.agents ?? [], agent), title = `${held(agent === bound ? self : to)}이 ${verdict(end)}`
      await card(room, ref, title, brief(content.split('\n').at(-1), to) + '\n\n' + (end.result || noAnswer(end)))
    } catch { continue }
    db.prepare("UPDATE voice_requests SET state='carded' WHERE ref=?").run(ref)
    open--
  }
  return open
}

export const label = (agents: Agent[], id: string) => {
  const agent = agents.find(agent => agent.id === id)
  return agent?.name_ko || agent?.name || id
}
const letters = (text: string) => text.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
const escaped = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
const declined = /말고|(?:하지|보내지|맡기지)\s*(?:마|말)|아니(?:야|고|라)|취소|됐어|[?？]\s*$/

export function called(text: string, agents: Agent[], answering = false) {
  if (answering && declined.test(text)) return []
  const heard = text.normalize('NFKC').toLowerCase()
  const hits = agents.flatMap(agent => [agent.name_ko, agent.name, agent.id].flatMap(name => {
    const key = letters(name ?? ''), spoken = `(?<![\\p{L}\\p{N}])${[...key].join('[\\s_-]*')}`
    const address = new RegExp(answering ? spoken : `${spoken}\\s*(?:님|씨)?(?:한테|에게|께|더러|보고(?!서)|\\s*(?:시켜(?:서|줘)?|물어봐줘|맡겨줘|해달라고해)(?![\\p{L}\\p{N}]))|^\\s*${spoken}(?:님|씨|야|아)?\\s*[.,!?]`, 'u')
    return key.length > 1 && address.test(heard) ? [{ agent, key }] : []
  }))
  const longest = hits.filter(hit => !hits.some(other => other.key !== hit.key && other.key.includes(hit.key)))
  return [...new Set(longest.map(hit => hit.agent))]
}

export function namedRequest(text: string, agents: Agent[], action: boolean) {
  if (!action && !text.includes('달라고')) return false
  const found = called(text, agents)
  if (found.length !== 1) return false
  if (action) return !/지\s*(?:마(?:세요)?|말아(?:\s*줘)?)[\s.!?？]*$/.test(text)
  if (/달라고\s*[가-힣]+\s*(?:줘|줄래)[\s.!?？]*$/.test(text)) return true
  const [agent] = found
  return /달라고\s*해[\s.!]*$/.test(text) && [agent.name_ko, agent.name, agent.id].some(name => name && letters(text).startsWith(letters(name)))
}

export function ledger(jobs: Job[], { agentId, channelId, parentId }: Target, read: Read, db: DatabaseSync,
  say: (text: string, kind: Speech, refs?: string[], title?: string) => void, idle: () => boolean, assign: (job: Job, id: string) => void) {
  const prefix = 'discord:' + channelId + ':'
  const start = BigInt(Date.now() - 1420070400000) << 22n
  const mark = db.prepare('UPDATE voice_requests SET state=?,agent=? WHERE ref=?')
  let nextStatus = Date.now() + 30_000, progressPaused = false
  let answering: Answering | undefined
  const busy = () => !!answering && !answering.play?.signal.aborted
  const find = (state: State) => jobs.find(job => job.state === state)
  const waiting = () => jobs.filter(job => job.state === 'waiting')
  const live = (job: Job) => !job.quiet && (['sending', 'sent', 'running'].includes(job.state) || job.state === 'waiting' && !!job.decision)

  function speechDecision(decision: SpeechDecision) {
    if (decision === 'stop') progressPaused = true
    else if (decision === 'continued') progressPaused = false
  }

  function store(job: Job, state: string) { mark.run(state, job.agent, job.ref) }

  function stage(job: Job, state: 'held' | 'sent') {
    job.state = state
    store(job, state === 'sent' ? 'accepted' : state)
    if (state === 'sent') nextStatus = Date.now() + 30_000
  }
  function fail(job: Job, result: string, state: string) {
    Object.assign(job, { state: 'failed', result, told: 'full' })
    store(job, state)
  }

  function told(refs: string[], part: 'part' | 'full') {
    for (const job of jobs) if (refs.includes(job.ref) && job.told !== 'full') {
      job.told = part
      store(job, 'told')
    }
  }

  function track(message: string) {
    const known = jobs.find(job => job.message === message)
    if (known) return known
    const job: Job = { ref: message, agent: agentId, to: '', content: '', state: 'sent', told: 'no', message,
      origin: inputOf(channelId, message), channels: [channelId, parentId ?? channelId] }
    jobs.push(job)
    nextStatus = Date.now() + 30_000
    return job
  }

  const recent = () => jobs.filter(job => job.request).slice(-20)
  function receipts(failed: () => void) {
    const ready: Receipts = new Map()
    for (const job of recent()) if (job.state === 'sent' || job.state === 'running')
      void outcome(read, job).then(value => { if (value) ready.set(job, value) }, failed)
    return ready
  }

  function task(job: Job, state: State): Task {
    const { to, name = '', result, told, terminal } = job
    const item: Task = job.request ? { to, name, state } : { state }
    const pending = awaitingRecord(job), incomplete = partial(job)
    if (pending || incomplete) item.terminal = terminal
    if (pending || incomplete && told !== 'no') item.result = report(job)
    else if (result && told !== 'no') item.result = result
    if (item.result && !pending) item.heard = told === 'full'
    return item
  }

  function tasks(active?: string, ready?: Receipts) {
    const list = recent().map(job => {
      const receipt = ready?.get(job)
      update(job, receipt)
      return task(job, ready && !receipt && job.state === 'running' ? 'sent' : job.state)
    })
    const current = active ? jobs.find(job => job.message === active) : list.length ? undefined : jobs.at(-1)
    if (current?.message && !current.request && !current.quiet && (awaitingRecord(current) || partial(current)))
      list.push(task(current, current.state))
    else if (active && (!current || !current.request && live(current))) list.push({ state: 'running' })
    return list
  }

  async function snapshot() {
    const w = await read<Watcher>(`/api/channels/${channelId}/watcher-state`)
    const id = w?.mailbox_active_user_msg_id
    return () => {
      if (w?.relay_health?.channel_id !== channelId || !snowflake(id)) return
      if (w.relay_health.active_turn === 'foreground') return id
      track(id).quiet = true
    }
  }

  async function stop(job: Job | { to: string; turn: string; ref?: never; decision?: never }, turns = new Set<string>()) {
    if (job.ref && awaitingRecord(job)) return report(job)
    if (job.decision && !job.turn) {
      const closed = await job.decision('close').catch(() => undefined)
      if (closed?.ok) job.deferred = false
      const end = await outcome(read, job).catch(() => undefined)
      if (end && awaitingRecord(end)) return report({ ...job, ...end })
      if (end?.state === 'done' || end?.state === 'failed') return '이미 끝난 일이야.'
      if (end?.turn) Object.assign(job, end)
      if (!job.turn && closed?.ok) {
        if (job.state === 'waiting') job.state = 'sent'
        const post = await job.decision().catch(() => undefined)
        const text = '결정 글을 닫았어.'
        if (!post?.ok || post.delivery !== null && post.delivery_detail !== 'request_closed') return text + ' 전송 여부는 더 확인할게.'
        fail(job, text, 'declined')
        return text
      }
    }
    const { to, turn, ref, decision } = job
    if (turn && turns.has(turn)) return ''
    if (turn) turns.add(turn)
    const [, channel, id] = (to === self || decision) && turn?.split(':') || []
    if (decision && !id) return '중단을 확인 못 했어. 결정 글을 확인해 줘.'
    const request = id ? read<{ ok: boolean }>(`/api/turns/${channel}/cancel`, { expected_message_id: id })
      : read<{ ok: boolean }>('/api/automations/control', { action: 'stop', scope: 'item', id: 'delegation:' + ref })
    const { ok } = await request.catch(() => ({ ok: false }))
    const name = to === self ? '작업' : held(to)
    return ok ? `${name}을 멈춰 달라고 했어.` : `${name}이 멈췄는지 확인 못 했어.`
  }

  async function cancel(foreground: Promise<string | undefined>) {
    const going = jobs.filter(job => !job.decision && job.halted !== undefined && ['sending', 'waiting'].includes(job.state))
    const kept = jobs.filter(job => !job.decision && !going.includes(job) && ['judging', 'held', 'waiting'].includes(job.state))
    for (const job of [...going, ...kept]) job.halted = true
    for (const job of kept) fail(job, dropped, 'declined')
    const active = jobs.filter(job => live(job) && job.request && !going.includes(job))
    const queued = active.filter(job => job.decision && !job.turn)
    const target = active.findLast(job => !queued.includes(job))
    const turns = new Set<string>()
    const stopping = queued.map(job => stop(job, turns))
    const id = !going.some(job => job.state === 'waiting') && await foreground
    if (target) stopping.push(stop(target, turns))
    else if (id) stopping.push(stop({ to: self, turn: prefix + id }, turns))
    const replies = await Promise.all(stopping)
    if (kept.length) replies.push(dropped)
    const text = [...new Set(replies.filter(Boolean))].join(' ')
    if (text || !going.length) say(text || absent, 'reply')
  }

  async function discover() {
    const page = await read<{ agent_id: string; transcripts: Transcript[] }>(
      `${agentPath(agentId)}/transcripts?channel_id=${channelId}&events=summary&limit=32`)
    if (page?.agent_id !== agentId) return
    for (const row of page.transcripts) {
      if (row.channel_id !== channelId || row.dispatch_id || row.parent_turn_id || !row.turn_id.startsWith(prefix)) continue
      const id = row.turn_id.slice(prefix.length)
      if (snowflake(id) && BigInt(id) >= start) track(id)
    }
  }

  function update(job: Job, end?: Outcome) {
    if (!end || !live(job)) return
    if (job.terminal && !end.terminal) return
    if (job.state === 'sending') stage(job, 'sent')
    if (job.decision && !job.turn && end.state === 'running')
      say(job.to === self ? '시작했어.' : `${job.to}${batchim(job.to) ? '이' : '가'} 시작했어.`, 'progress', [job.ref])
    if (!job.message || end.terminal) Object.assign(job, end)
  }

  function tell(reply?: Answering) {
    for (const job of jobs) {
      if (busy() && answering !== reply) return
      if (reply && !job.request) continue
      if (job.told !== 'no' || job.state !== 'done' && job.state !== 'failed') continue
      const repeated = jobs.some(other => other !== job && job.turn &&
        (other.turn === job.turn ? other.told !== 'no' : other.quiet && prefix + other.message === job.turn))
      const text = job.quiet || repeated ? '' : report(job)
      if (text) {
        const from = !job.to || job.to === self ? '비서' : job.to
        const title = `${from} ${partial(job) ? '일부 완료' : job.state === 'done' ? '결과' : '실패'}${job.name ? ' · ' + job.name : ''}`
        job.told = 'queued'
        say(text, 'result', [job.ref, ...reply?.asked ?? []], title)
        if (reply) return true
      } else told([job.ref], 'full')
    }
  }

  async function poll(failed: () => void) {
    const id = await snapshot().then(current => current()).catch(failed)
    if (id) track(id)
    await discover().catch(failed)
    for (const job of jobs.filter(live)) await outcome(read, job, id => assign(job, id)).then(end => update(job, end)).catch(failed)
    for (const job of jobs) if (job.message && live(job) && !job.terminal) job.state = job.message === id ? 'running' : 'sent'
    tell()
    if (progressPaused || Date.now() < nextStatus || busy() || !idle() || !jobs.some(job => live(job) && job.state === 'running')) return
    nextStatus = Date.now() + 30_000
    say(running, 'progress')
  }

  function begin(next: Answering) { return answering = next }
  function end(mine: Answering) {
    if (answering !== mine) return false
    answering = undefined
    return true
  }
  function take() {
    const open = busy() ? answering : undefined
    answering = undefined
    open?.play?.cut()
    return open
  }
  function sounded(kind: string, refs: string[]) {
    if (answering?.asked === refs) answering = undefined
    if (kind === 'result') told(refs, 'part')
  }
  function leave() {
    answering = undefined
    for (const job of jobs) if (job.told === 'queued') job.told = 'no'
  }
  return { add(job: Job) { jobs.push(job); return job }, find, waiting, store, stage, fail, told, tell, tasks, receipts, snapshot, cancel, stop, poll, speechDecision, busy, begin, end, take, sounded, leave }
}
