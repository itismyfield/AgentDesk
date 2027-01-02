import type { DatabaseSync } from 'node:sqlite'
import { absent, handed, running, stillWorking } from './fillers.ts'
import type { SpeechDecision } from './player.ts'
import { maxTextBytes } from './tts.ts'

export interface Target { agentId: string; channelId: string; parentId?: string }
export type Speech = 'notice' | 'reply' | 'result' | 'progress'
export type Api = (path: string, init: RequestInit, before?: () => void) => Promise<Response>
export type Read = <T>(path: string, body?: object) => Promise<T>
export type State = 'judging' | 'asking' | 'waiting' | 'held' | 'sending' | 'sent' | 'running' | 'done' | 'failed'
export interface Agent { id: string; name?: string; name_ko?: string | null; peer_keywords?: string[] | null }
interface Input { agent: string; origin: string; channels?: string[]; confirmedTurn?: string }
interface Outcome {
  state: State; turn?: string; result?: string; retained?: boolean
  terminal?: { status?: string; answer_absence_reason?: string }
}
export type Receipts = Map<Job, Outcome | undefined>
export interface Decision { ok: boolean; publication?: string; forum_thread_id?: string; forum_id?: string; delivery?: string | null; delivery_detail?: string | null }
export interface Job extends Input, Outcome {
  ref: string; to: string; request?: string; name?: string; nameMissing?: boolean; nameFrozen?: boolean; acknowledged?: boolean; started?: boolean; content: string; direct?: boolean; since?: number; reminded?: boolean; askedAgain?: boolean
  message?: string; decision?: (action?: 'close') => Promise<Decision | null>; deferred?: boolean; halted?: boolean; quiet?: boolean; told: 'no' | 'queued' | 'part' | 'full'
}
export type Task = Pick<Job, 'state' | 'name' | 'result' | 'terminal' | 'retained'> & { to?: string; heard?: boolean; unconfirmed?: boolean }
export interface Answering { asked: string[]; uncertain?: string; recalling?: boolean; play?: { signal: AbortSignal; cut(): void } }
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
export const self = '나'
export const later = '앞 일이 끝나길 기다리고 있어. 아직 접수되지 않았어.'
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

type Verb = { ask: string; did: string; doing: string; not: string; will: string }
const doing = (noun: string): Verb => ({ ask: noun + '해', did: noun + '했', doing: noun + '하는', not: noun + '하지', will: noun + '할게' })
const verbs: Record<string, Verb> = { 검색: { ask: '찾아봐', did: '찾아봤', doing: '찾아보는', not: '찾아보지', will: '찾아볼게' },
  조사: { ask: '알아봐', did: '알아봤', doing: '알아보는', not: '알아보지', will: '알아볼게' },
  생성: { ask: '만들어', did: '만들었', doing: '만드는', not: '만들지', will: '만들게' },
  확인: doing('확인'), 점검: doing('점검'), 비교: doing('비교'), 정리: doing('정리'), 작업: doing('처리') }
export const ownWork = new RegExp(`[을를]내가(?:${Object.values(verbs).map(({ will }) => will).join('|')})`)
const look: Verb = { ask: '봐', did: '봤', doing: '보는', not: '보지', will: '볼게' }
const who = (to: string) => to === self ? '내가' : to + (batchim(to) ? '이' : '가')
const baseName = (name = '') => name.replace(/ ?\d+번$/, '')
function deed(name = '') {
  const plain = baseName(name), at = plain.lastIndexOf(' '), verb = verbs[plain.slice(at + 1)]
  const thing = (verb ? plain.slice(0, Math.max(at, 0)) : plain) || '그 일'
  return { thing: thing + (batchim(thing) ? '을' : '를'), ...verb ?? (plain ? look : verbs.작업) }
}
const progress = ({ name, to = '' }: Pick<Task, 'name' | 'to'>) => `${who(to)} ${deed(name).thing} 아직 ${deed(name).doing} 중이야.`
export function accepted({ name, to, decision, state }: Job) {
  const { thing, ask, not, will } = deed(name)
  if (!decision) return to === self ? `${thing} 내가 ${will}.` : `${to}한테 ${thing} ${ask} 달라고 했어.`
  return state === 'sent' ? `${who(to)} ${thing} ${ask} 달라는 부탁을 받았어. 아직 시작은 확인 못 했어.`
    : state === 'done' ? `${who(to)} ${thing} ${ask} 달라는 부탁을 받았어.` : `${who(to)} ${thing} ${not.slice(0, -1)}기 시작했어.`
}
const ends = Object.values({ ...verbs, look }).flatMap(({ did, not }) => [did + '어', not + ' 못했어']).join('|')
const lead = new RegExp(`^(?:(?:내가|[^.]+?[이가]) [^.]+?[을를] (?:일부만 )?(?:${ends})|[^.]+? 일은 맡기지 못했어|일부 완료됐어)\\.(?: |$)`)
export const unled = (text: string) => text.replace(lead, '')

const awaitingRecord = (end: Outcome) => end.state === 'sent' && end.terminal?.answer_absence_reason === 'record_missing'
const partial = (end: Outcome) => end.state === 'done' && end.terminal?.status === 'partial'
const verdict = (end: Outcome) => partial(end) ? '일부 완료됐어' : end.state === 'done' ? '끝났어' : '실패했어'
const noAnswer = (end: Outcome) => partial(end) ? '확인된 답은 없어.' : '남긴 답은 없어.'

export function report(job: Task) {
  const { state, to = '', name, result } = job
  const anonymous = !to && name === undefined
  if (anonymous && job.terminal?.answer_absence_reason === 'no_reply') return ''
  const { thing, did, doing, not } = deed(name), subject = who(to) + ' ' + thing + ' '
  if (awaitingRecord(job)) return anonymous ? '끝났는데 답을 아직 못 받았어.' : subject + did + '는데 답을 아직 못 받았어.'
  const sentences = new Intl.Segmenter('ko', { granularity: 'sentence' }).segment(aloud(result ?? '', to).slice(0, 400))
  const text = Array.from(sentences, s => s.segment).slice(0, 2).join('').trim()
  if (anonymous && !partial(job)) return state === 'done' ? text : ''
  const head = anonymous ? verdict(job) : state !== 'failed' ? subject + (partial(job) ? '일부만 ' : '') + did + '어'
    : to ? subject + not + ' 못했어' : `${thing} ${doing} 일은 맡기지 못했어`
  return `${head}. ${text || (state === 'failed' ? '' : noAnswer(job))}`.trimEnd()
}

export function statusText(tasks: Task[]) {
  const last = tasks.at(-1)
  if (!last) return absent
  const current = tasks.findLast(task => task.state === 'running' && task.to !== undefined)
  if (current?.name) return progress(current)
  if (tasks.some(task => task.state === 'running')) return running
  if (last.state === 'waiting') return '아직 시작한 건 확인 못 했어. 결정 글을 봐 줘.'
  if (last.unconfirmed || last.state === 'sending') return '진행 여부는 아직 몰라. 접수를 확인 중이야.'
  if (last.retained) return '접수됐지만 앞 일이 막혀 기다리고 있어.'
  if (last.state === 'held') return later
  if (last.state === 'asking') return '아직 담당을 정하지 못했어.'
  if (last.state === 'judging') return '아직 맡기기 전이야. 바로 맡겨도 되는 일인지 보고 있어.'
  if (awaitingRecord(last) || partial(last)) return last.result ?? report(last)
  return last.state === 'done' || last.state === 'failed' ? report(last) : handed
}

export async function outcome(read: Read, { agent, origin, channels, confirmedTurn: expected }: Input, resolve?: (id: string) => void): Promise<Outcome | undefined> {
  const r = await read<Result>(agentPath(agent) + '/input-result?origin_id=' + encodeURIComponent(origin))
  if (!r?.ok || r.contract !== 'input-result-v1' || r.origin_id !== origin || typeof r.agent_id !== 'string' || !r.agent_id || r.agent_id === 'auto' ||
      (agent !== 'auto' && r.agent_id !== agent) || (channels && !channels.includes(r.channel_id))) return
  if (r.turn_id && expected && r.turn_id !== expected) return
  if (agent === 'auto' && ['accepted', 'consumed', 'retained'].includes(r.consumption)) resolve?.(r.agent_id)
  if (r.consumption === 'accepted' || r.consumption === 'retained') return { state: 'sent', retained: r.consumption === 'retained' }
  if (r.consumption !== 'consumed') return
  const t = r.terminal, turn = r.turn_id
  if (!t) return { state: 'running', turn }
  if (t.answer_absence_reason === 'record_missing' && Date.now() - Date.parse(t.confirmed_at) < 120_000)
    return { state: 'sent', turn, terminal: { answer_absence_reason: t.answer_absence_reason } }
  const terminal = { status: t.status, answer_absence_reason: t.answer_absence_reason }
  if (t.outcome === 'cancelled' || t.status === 'cancelled') return { state: 'failed', turn, terminal: { ...terminal, status: 'cancelled' }, result: '중간에 멈췄어.' }
  if (t.outcome !== 'completed' || t.status === 'failed') return { state: 'failed', turn, terminal }
  const text = turn && t.final_answer_boundary?.turn_id === turn ? t.summary?.trim() || t.final_answer_text?.trim() : ''
  return { state: 'done', turn, terminal, result: text?.slice(0, 1200) }
}

type RecoveryScope = { owner: string; channel: string }
export function pendingRequests(db: DatabaseSync, live: string, scope: RecoveryScope) {
  return db.prepare(`SELECT r.ref,r.room,r.agent,l.title AS name,CASE r.state WHEN 'posted' THEN 'decision:'||r.decision
    WHEN 'accepted' THEN r.ref WHEN 'sending' THEN r.ref WHEN 'unknown' THEN r.ref END AS origin
    FROM recent_voice_requests r LEFT JOIN recent_voice_log l ON l.ref=r.ref
    WHERE r.room IS NOT NULL AND r.server_card=0 AND r.state IN ('posted','accepted','sending','unknown','ready','held','judging')
    AND substr(r.ref,1,length(?))<>? AND r.owner=? AND r.channel=?`
  ).all(live, live, scope.owner, scope.channel) as
    { ref: string; room: string; agent: string; name: string | null; origin: string | null }[]
}

export async function leftover(db: DatabaseSync, read: Read, live: string, bound: string, card: (room: string, ref: string, title: string, text: string) => Promise<string>, scope: RecoveryScope) {
  const pending = pendingRequests(db, live, scope)
  let open = pending.length
  const stillPending = db.prepare("SELECT 1 FROM recent_voice_requests WHERE ref=? AND owner=? AND channel=? AND server_card=0 AND state IN ('posted','accepted','sending','unknown','ready','held','judging')")
  for (const { ref, room, agent, name, origin } of pending) {
    if (!snowflake(room)) continue
    try {
      let actual = agent
      const end: Outcome | undefined = origin ? await outcome(read, { agent, origin }, id => actual = id) : { state: 'failed', result: '통화가 끝나서 보내지 않았어.' }
      if (end?.state !== 'done' && end?.state !== 'failed') continue
      const list = await read<{ agents: Agent[] } | null>('/api/agents')
      const to = actual === 'auto' ? '' : label(list?.agents ?? [], actual), title = `${held(actual === bound ? self : to)}이 ${verdict(end)}`
      if (!stillPending.get(ref, scope.owner, scope.channel)) { open--; continue }
      const message = await card(room, ref, title, (name || '이전 음성 요청') + '\n\n' + (end.result || noAnswer(end)))
      if (!snowflake(message)) continue
      db.exec('BEGIN IMMEDIATE')
      try {
        db.prepare('INSERT OR IGNORE INTO voice_posts(channel,message) VALUES(?,?)').run(room, message)
        db.prepare("UPDATE voice_requests SET state='carded',message=? WHERE ref=? AND room=?").run(message, ref, room)
        db.exec('COMMIT')
      } catch (error) { db.exec('ROLLBACK'); throw error }
      open--
    } catch { continue }
  }
  return open
}

export const label = (agents: Agent[], id: string) => {
  const agent = agents.find(agent => agent.id === id)
  return agent?.name_ko || agent?.name || id
}
const letters = (text: string) => text.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
const loose = (text: string) => [...letters(text)].join('[^\\p{L}\\p{N}]*')
const adverb = '(?:그럼|그러면|그런데|근데|그래서|그리고|그래|자|야|음|어|아|응|저기|혹시|일단|다시|아까|방금|지금|현재|이제|오늘|어제|최근|마지막|내가|제가|우리가|\\S*비서야?)(?:에|부터|까지)?'
const entrusted = '(?:\\S*(?:긴|킨|던|된|낸|는|은|나온|끝난|중인)|(?:부탁|요청|지시|의뢰|말|얘기|이야기|시작)?한)'
const everything = new RegExp(`^(?:${adverb}(?:\\s+|$))*(?:(?:(?:(?:${adverb}|\\S*(?:한테|에게|까지|부터|에서|에|랑|라고|하고|돌고|진행))\\s+)*${entrusted}|그|이|내)?\\s*(?:거|것|일|작업|조사|결과)들?(?:이?랑|[은는을를이가도의과])?)?$`, 'u')
const escaped = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
const recipientPattern = (name: string) => new RegExp(
  `^\\s*(?:${adverb}[\\s,，]+)*${name}(?:님|씨)?(?:한테|에게|께|이?야|으?로|이|가)?` +
  '(?:\\s*(?:맡겨|맡길게|부탁해|부탁할게|시켜|해\\s*달라고\\s*해|해|보내)(?:\\s*(?:줘|줄래|주세요|봐))?)?[\\s.!?？]*$', 'u')
const possibleRecipient = recipientPattern('[\\p{L}\\p{N}_-]{1,16}')
const declined = /말고|(?:하지|보내지|맡기지)\s*(?:마|말)|아니(?:야|고|라)|취소|됐어|(?<!줄래)[?？]\s*$/

export function recipientReply(text: string): 'retry' | 'question' | 'classify' | 'other' {
  if (!declined.test(text)) return possibleRecipient.test(text) ? 'retry' : 'classify'
  if (!possibleRecipient.test(text)) return 'other'
  return /[?？]\s*$/.test(text) ? 'question' : 'other'
}

export function namesOf(agent: Agent) {
  const aliases = agent.peer_keywords?.filter(k => k.startsWith('호칭:')).map(k => k.slice(3).trim()) ?? []
  return [agent.name_ko, agent.name, agent.id, ...aliases].filter((s): s is string => !!s)
}

const assignedPattern = (name: string) => new RegExp(
  `^\\s*${name}(?:\\s*(?:님|씨))?\\s*(?:한테|에게|께)?\\s*(?:맡겨|시켜|물어봐)` +
  '(?:\\s*(?:줘|줄래|주세요))?[\\s.!?]*$', 'u')
const mentionPattern = (name: string) => new RegExp(
  `${name}\\s*(?:님|씨)?(?:한테|에게|께|더러|보고|\\s*(?:맡겨|시켜|물어봐)|(?:야|아)\\s|(?:야|아)?\\s*[.,!?])`, 'u')

const within = (key: string, longer: string) => key !== longer && longer.includes(key)
function agentsMatching(text: string, agents: Agent[], pattern: (name: string) => RegExp, project = '') {
  const heard = text.normalize('NFKC').toLowerCase()
  const taken = project ? [...heard.matchAll(new RegExp(loose(project), 'gu'))].map(({ 0: part, index }) => [index, index + part.length]) : []
  const hits = agents.flatMap(agent => namesOf(agent).flatMap(name => {
    const key = letters(name), spoken = `(?<![\\p{L}\\p{N}])${[...key].join('[\\s_-]*')}`
    if (key.length < 2 && !(key.length && agent.peer_keywords?.some(k => k.startsWith('호칭:') && k.slice(3).trim() === name))) return []
    return [...heard.matchAll(new RegExp(pattern(spoken), 'gu'))].some(({ index }) =>
      !within(key, project) || !taken.some(([from, to]) => from <= index && index < to)) ? [{ agent, key }] : []
  }))
  const longest = hits.filter(hit => !hits.some(other => within(hit.key, other.key)))
  return [...new Set(longest.map(hit => hit.agent))]
}

export function called(text: string, agents: Agent[], answering = false) {
  if (answering && declined.test(text)) return []
  return agentsMatching(text, agents, answering ? recipientPattern : assignedPattern)
}

export const mentioned = (text: string, agents: Agent[]) => agentsMatching(text, agents, mentionPattern)

const unfinished = (job: Job) => job.state !== 'done' && job.state !== 'failed'
const spokenPattern = (name: string) => new RegExp(
  `${name}(?:\\s*(?:님|씨))?(?:이?가|[은는도의야아]|이야|이?랑|한테|에게)?(?![\\p{L}\\p{N}])`, 'u')
export type Project = { id: string; name: string; private: boolean }
const listed = new WeakMap<Job[], { projects: Project[]; order: number }>()
let listings = 0
export function listProjects(jobs: Job[], get: <T>(path: string) => Promise<T>) {
  const order = ++listings
  return get<{ projects: Project[] }>('/api/projects?limit=200').then(({ projects }) => {
    if (order > (listed.get(jobs)?.order ?? 0)) listed.set(jobs, { projects, order })
  }).catch(() => {})
}
const projectsOf = (jobs: Job[]) => listed.get(jobs)?.projects ?? []
function oneSoundApart(heard: string, name: string) {
  const [short, long] = [heard, name].map(text => [...text.normalize('NFD')]).sort((a, b) => a.length - b.length)
  if (short.length < 4 || heard.replace(/\D/g, '') !== name.replace(/\D/g, '')) return false
  const at = long.findIndex((sound, i) => sound !== short[i]), rest = long.slice(at + 1).join('')
  return rest === short.slice(at).join('') || rest === short.slice(at + 1).join('')
}
function projectsIn(text: string, projects: Project[]) {
  const words = text.normalize('NFKC').toLowerCase().split(/[^\p{L}\p{N}]+/u), query = words.join('')
  const starts = words.map((_, i) => words.slice(i).join(''))
  const hits = projects.flatMap(project => {
    const key = letters(project.name), exact = query.includes(key)
    const span = exact ? key : key.length < 3 ? undefined : [0, 1, -1].flatMap(more => starts.map(start => start.slice(0, key.length + more))).find(span => oneSoundApart(span, key))
    return span && key.length > 1 ? [{ project, span, exact }] : []
  })
  const longest = hits.filter(hit => hits.every(other => other.span.length <= hit.span.length))
  const exact = longest.filter(hit => hit.exact), best = exact.length ? exact : longest
  return { span: best[0]?.span ?? '', found: best.map(hit => hit.project) }
}
const replyEnd = /^(?:프로젝트)?(?:[은는이가을를도]|으?로|쪽|이?야|이?요|이에요|예요|입니다|[을를]?(?:말이야|말한거(?:야|예요)?|말하는거야))?$/
export function projectReply(text: string, asked: Project[]) {
  const query = letters(text), exact = asked.filter(({ name }) => query.includes(letters(name)))
  const { span, found } = projectsIn(text, exact.length ? exact : asked)
  if (found.length === 1 && query.startsWith(span) && replyEnd.test(query.slice(span.length))) return found[0].id
}

export function agentWork(text: string, agents: Agent[], jobs: Job[], own: string) {
  const { span } = projectsIn(text, projectsOf(jobs)), named = agentsMatching(text, agents, spokenPattern, span)
  const spoken = named.filter(agent => agent.id !== own)
  if (!spoken.length) return named.length ? 'active' : span ? 'none' : undefined
  const theirs = jobs.filter(job => job.request && spoken.some(agent => job.agent === agent.id))
  if (theirs.some(unfinished)) return 'active'
  return theirs.length ? 'ended' : 'none'
}

type Turn = { status: string }
type Board = { project: { board?: { id: string; name: string }[] } }
type Items = { items: { title: string; stage: string; status: string }[] }
const turns: Record<string, string> = { turn_active: '일하는 중이야.', awaiting_user: '답을 기다리는 중이야.', awaiting_bg: '돌려 둔 일이 끝나기를 기다리는 중이야.' }
const titled = (title: string) => title.replace(/https?:\/\/\S+|\S*[\\/]\S*/g, ' ').replace(/#?\d{3,}/g, ' ').replace(/[#*`|_()[\]{}<>]/g, ' ').replace(/\s+/g, ' ').trim().slice(0, 60)

export async function currentStatus(text: string, agents: Agent[], jobs: Job[], own: string, get: <T>(path: string) => Promise<T>, chosen?: string, ask?: (projects: Project[]) => void) {
  await listProjects(jobs, get)
  const projects = projectsOf(jobs)
  const { span, found } = chosen ? { span: '', found: projects.filter(({ id }) => id === chosen) } : projectsIn(text, projects)
  const spoken = chosen ? [] : agentsMatching(text, agents, spokenPattern, span).filter(agent => agent.id !== own)
  if (spoken.length) return (await Promise.all(spoken.map(async agent => {
    const { status } = await get<Turn>(agentPath(agent.id) + '/turn'), name = label(agents, agent.id)
    const job = jobs.find(job => job.request && job.agent === agent.id && job.state === 'running')
    return job ? progress(job) : `${name}${batchim(name) ? '은' : '는'} 지금 ${turns[status] ?? '하는 일이 없어.'}`
  }))).join(' ')
  if (found.length > 1) {
    if (!ask || found.some(project => project.private)) return '어느 프로젝트인지 찾지 못했어.'
    ask(found)
    const names = found.slice(0, 2).map(project => project.name).join(', ')
    return names + (found.length > 2 ? ' 말고도 비슷한 프로젝트가 있어. 어느 프로젝트야?' : ' 중 어느 프로젝트야?')
  }
  const [project] = found
  if (!project || project.private) return
  const path = '/api/projects/' + encodeURIComponent(project.id)
  const [{ items }, detail] = await Promise.all([get<Items>(path + '/status'), get<Board>(path).catch(() => undefined)])
  const going = items.filter(({ status }) => ['running', 'needs_decision'].includes(status)), { name } = project
  if (!going.length) return `${name}${batchim(name) ? '은' : '는'} 지금 ${items.some(({ status }) => ['waiting', 'ready'].includes(status)) ? '시작을 기다리는 일만 있어.' : '진행 중인 일이 없어.'}`
  const told = going.slice(0, 2).map(({ title, stage, status }) => {
    const step = detail?.project.board?.find(column => column.id === stage)?.name, named = titled(title) || '이름을 읽기 어려운 일'
    return `${named}${status === 'needs_decision' ? `${batchim(named) ? '은' : '는'} 결정을 기다리고 있어.` : step ? `, 지금 ${step} 단계야.` : ', 지금 진행 중이야.'}`
  })
  return `${name}에서 ${told.join(' ')}${going.length > 2 ? ` 그 밖에 ${going.length - 2}개가 더 돌고 있어.` : ''}`
}

export function namedRequest(text: string, agents: Agent[], action: boolean) {
  if (!action && !text.includes('달라고')) return false
  const found = mentioned(text, agents)
  if (found.length !== 1) return false
  if (action) return !/지\s*(?:마(?:세요)?|말아(?:\s*줘)?)[\s.!?？]*$/.test(text)
  if (/달라고\s*[가-힣]+\s*(?:줘|줄래)[\s.!?？]*$/.test(text)) return true
  const [agent] = found
  return /달라고\s*해[\s.!]*$/.test(text) && namesOf(agent).some(name => name && letters(text).startsWith(letters(name)))
}

export function ledger(jobs: Job[], { agentId, channelId, parentId }: Target, read: Read, db: DatabaseSync,
  say: (text: string, kind: Speech, refs?: string[], title?: string, answerRefs?: string[], missed?: string) => void, idle: () => boolean, assign: (job: Job, id: string) => void, received: (job: Job) => void, missed: (refs: string[], cause: string) => void, recipients: (text: string) => Agent[]) {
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
    if (state === 'sent') { job.since = Date.now(); nextStatus = job.since + 30_000 }
  }
  function fail(job: Job, result: string, state: string) {
    Object.assign(job, { state: 'failed', result, told: 'full' })
    store(job, state)
    if (state === 'declined') missed([job.ref], 'cancelled')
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

  const named = () => jobs.filter(job => job.request)
  const subjectWords = (job: Job) => (job.name ?? '').split(' ').filter(word => word.length >= 2 && !/^(확인|검색|조사|작업|비교|생성|정리|\d+번)$/.test(word))
  function matching(text: string, plural = false) {
    const candidates = named()
    const query = letters(text)
    const exact = candidates.filter(job => job.name && query.includes(letters(job.name)))
    if (exact.length) return exact.filter(job => {
      const name = letters(job.name!)
      return exact.filter(other => letters(other.name!).length > name.length && letters(other.name!).includes(name))
        .reduce((remaining, other) => remaining.replaceAll(letters(other.name!), ''), query).includes(name)
    })
    const ordinal = query.match(/(?<!\d)(\d+)번/)
    if (ordinal) return candidates.slice(Number(ordinal[1]) - 1, Number(ordinal[1]))
    if (/첫째|첫번째|첫번/.test(query)) return candidates.slice(0, 1)
    if (!plural && /방금|마지막|최근/.test(query)) return candidates.slice(-1)
    if (candidates.length === 1 && /맡긴일|그일|그작업|그조사/.test(query)) return candidates
    const bySubject = candidates.filter(job => subjectWords(job).some(word => query.includes(letters(word))))
    if (bySubject.length) return bySubject
    const { span } = projectsIn(text, projectsOf(jobs))
    const byAgent = candidates.filter(job => job.to && job.to !== self && query.includes(letters(job.to)) && !within(letters(job.to), span))
    return byAgent.length ? byAgent : undefined
  }
  function singleSubject(matches: Job[], query: string, text: string) {
    if (!matches.length || /\d+번|첫째|첫번/.test(query)) return matches
    const name = baseName(matches[0].name)
    if (!name || !matches.every(job => baseName(job.name) === name)) return matches
    const attempts = query.includes(letters(name)) ? named().filter(job => baseName(job.name) === name) : matches
    if (attempts.length < 2) return attempts
    const agents = recipients(text)
    const addressed = attempts.filter(job => agents.some(agent => agent.id === job.agent ||
      job.agent === 'auto' && recipients(job.request!).some(other => other.id === agent.id)))
    const candidates = addressed.length ? addressed : attempts
    if (/거절|실패|못했|못한|못해|안됐|취소/.test(query)) {
      const failures = candidates.filter(job => job.state === 'failed')
      if (failures.length) return failures
    }
    const lastSuccess = candidates.findLastIndex(job => job.state !== 'failed')
    return candidates.filter((job, index) => job.state !== 'failed' || index > lastSuccess)
  }
  function selection(text: string) {
    const query = letters(text)
    const both = /둘다|두(?:일|작업|조사|가지|개)(?:다|모두)/.test(query)
    const collective = both || /모두|전부/.test(query)
    const groupQuery = /(?:둘다|모두|전부|두(?:일|작업|조사|가지|개)(?:다|모두))(?:의)?(?:(?:어떻게됐|어디까지됐|끝났)(?:어|니|나요)?|(?:결과(?:를)?|진행상황(?:을)?)(?:알려|말해|보여)(?:줘|줄래|주세요)?)$/.exec(query)
    const group = !!groupQuery
    const current = /^(?:지금|현재)(?:은)?(?:뭐|무엇)(?:를)?하고있(?:어|니|나요)?$/.test(query)
    const spoken = text.normalize('NFKC').toLowerCase()
    const subject = groupQuery ? spoken.slice(0, spoken.search(new RegExp(loose(groupQuery[0]) + '[^\\p{L}\\p{N}]*$', 'u'))) : ''
    const matches = current ? undefined : group ? matching(subject, true) : matching(text)
    const keys = (matches ?? []).flatMap(job => [job.name ?? '', job.to === self ? '' : job.to, ...subjectWords(job)])
      .map(loose).filter(Boolean).sort((a, b) => b.length - a.length)
    const rest = keys.length ? subject.split(new RegExp(`(?:${keys.join('|')})(?:\\s*(?:이?랑|과|와|하고|그리고|및)|[은는도의이가])?`, 'u')) : [subject]
    const unknown = group && rest.map(part => part.replace(/[^\p{L}\p{N}]+/gu, ' ').trim())
      .some((part, index) => !everything.test(part) && (index === rest.length - 1 || !everything.test(part + ' 일')))
    const multiple = collective || /다른일|몇개|어떤일들/.test(query)
    const selected = matches && !multiple ? singleSubject(matches, query, text) : matches ?? named()
    const ambiguous = unknown || (both ? selected.length !== 2 : !multiple && selected.length > 1)
    return { selected, matches, current, group, ambiguous }
  }
  function receipts(failed: () => void, text: string) {
    const ready: Receipts = new Map()
    const { selected, ambiguous, current } = selection(text)
    for (const job of !ambiguous || current ? selected : []) if (live(job)) {
      ready.set(job, undefined)
      void outcome(read, job, id => assign(job, id)).then(value => { ready.set(job, value) }, failed)
    }
    return ready
  }

  function task(job: Job, state: State): Task {
    const { to, name = '', result, told, terminal } = job
    const item: Task = job.request ? { to: state === 'failed' && !job.acknowledged ? '' : to, name, state } : { state }
    const pending = awaitingRecord(job), incomplete = partial(job)
    if (job.retained) item.retained = true
    if (pending || incomplete) item.terminal = terminal
    if (pending || incomplete && told !== 'no') item.result = report(job)
    else if (result) item.result = result
    if (item.result && !pending) item.heard = told === 'full'
    return item
  }

  function tasks(active?: string, ready?: Receipts, text = '') {
    const choice = selection(text), { selected, matches, group, current: currentOnly } = choice
    const list = selected.map(job => {
      const receipt = ready?.get(job), unanswered = ready?.has(job) && !receipt
      update(job, receipt)
      const item = task(job, unanswered && job.state === 'running' ? 'sent' : job.state)
      if (unanswered && live(job) && !awaitingRecord(job) && job.state !== 'held') item.unconfirmed = true
      if (choice.ambiguous && group || selected.length > 1 && !group) delete item.result
      return item
    })
    const current = active ? jobs.find(job => job.message === active || job.turn === prefix + active) : list.length ? undefined : jobs.at(-1)
    if (!group && !matches && current?.message && !current.request && !current.quiet && (awaitingRecord(current) || partial(current)))
      list.push(task(current, current.state))
    else if (!group && !matches && active && (!current || !current.request && live(current))) list.push({ state: 'running' })
    if (currentOnly) {
      const running = list.filter(item => item.state === 'running')
      const uncertain = list.filter(item => item.unconfirmed || item.state === 'sending' || item.state === 'sent' && !item.retained)
      return { ...choice, selected: [], tasks: running.length ? running : uncertain, ambiguous: running.length + uncertain.length > 1 }
    }
    return { ...choice, tasks: list }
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

  async function cancel(foreground: Promise<string | undefined>, ref?: string) {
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
    if (text || !going.length) say(text || absent, 'reply', ref ? [ref] : [])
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
    const confirming = job.state === 'sending' || job.state === 'waiting'
    if (job.state === 'sending') stage(job, 'sent')
    if (!job.message || end.terminal) Object.assign(job, { retained: false }, end)
    if (end.turn) job.confirmedTurn = end.turn
    if ((confirming || job.decision || !job.acknowledged) && job.request) received(job)
  }

  function tell(reply?: Answering, selected?: Job[]) {
    for (const job of jobs) {
      if (busy() && answering !== reply) return
      if (reply && (!job.request || selected && !selected.includes(job))) continue
      if (job.told !== 'no' || job.state !== 'done' && job.state !== 'failed') continue
      const repeated = jobs.some(other => other !== job && job.turn &&
        (other.turn === job.turn ? other.told !== 'no' : other.quiet && prefix + other.message === job.turn))
      const text = job.quiet || repeated ? '' : report(job)
      if (text) {
        const from = !job.to || job.to === self ? '비서' : job.to
        const title = `${from} ${partial(job) ? '일부 완료' : job.state === 'done' ? '결과' : '실패'}${job.name ? ' · ' + job.name : ''}`
        job.told = 'queued'
        const refs = [job.ref, ...reply?.asked ?? []]
        const missing = job.state === 'done' && job.result ? undefined : job.terminal?.status === 'cancelled' ? 'cancelled' : 'unanswered'
        say(text, 'result', refs, title, missing ? reply?.asked ?? [] : refs, missing)
        if (reply) return true
      } else told([job.ref], 'full')
    }
  }

  function tellGroup(reply: Answering, selected: Job[], tasks: Task[]) {
    let text = '', refs: string[] = []
    const flush = () => {
      if (!text) return
      say(text, refs.length ? 'result' : 'reply', [...refs, ...reply.asked], undefined, reply.asked)
      text = ''
      refs = []
    }
    for (const [index, task] of tasks.entries()) {
      const job = selected[index], ended = task.state === 'done' || task.state === 'failed'
      const status = ended ? report(job) : statusText([task])
      const part = !ended && task.name && task.state !== 'running' && !awaitingRecord(task) ? `${deed(task.name).thing} ${deed(task.name).doing} 일은, ${status}` : status
      if (Buffer.byteLength(text + ' ' + part) > maxTextBytes) flush()
      text = text ? text + ' ' + part : part
      if (ended && job.told === 'no') { job.told = 'queued'; refs.push(job.ref) }
    }
    flush()
  }

  async function poll(failed: () => void) {
    if (!listed.has(jobs)) void listProjects(jobs, read)
    const id = await snapshot().then(current => current()).catch(failed)
    if (id) track(id)
    await discover().catch(failed)
    for (const job of jobs.filter(live)) await outcome(read, job, id => assign(job, id)).then(end => update(job, end)).catch(failed)
    for (const job of jobs) if (job.message && live(job) && !job.terminal) job.state = job.message === id ? 'running' : 'sent'
    tell()
    const going = jobs.filter(job => live(job) && job.state === 'running')
    for (const job of going) job.since ??= Date.now()
    if (progressPaused || busy() || !idle()) return
    const waited = going.filter(job => job.request && !job.reminded && Date.now() - job.since! >= 10_000)
    if (waited.length) {
      for (const job of waited) job.reminded = true
      return say(stillWorking, 'progress')
    }
    const handedOver = new Set(jobs.filter(job => job.request).map(job => job.turn))
    if (Date.now() < nextStatus || !going.some(job => !job.request && !handedOver.has(prefix + job.message))) return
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
    return open?.recalling ? undefined : open
  }
  function sounded(kind: string, refs: string[]) {
    if (answering?.asked === refs) answering = undefined
    if (kind === 'result') told(refs, 'part')
  }
  function leave() {
    answering = undefined
    for (const job of jobs) if (job.told === 'queued') job.told = 'no'
  }
  return { matching, add(job: Job) { jobs.push(job); return job }, find, waiting, store, stage, fail, told, tell, tellGroup, tasks, receipts, snapshot, cancel, stop, poll, speechDecision, busy, begin, end, take, sounded, leave }
}
