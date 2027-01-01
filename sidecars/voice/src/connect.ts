import { randomBytes } from 'node:crypto'
import { answer, draftAnswer, fallbackName, taskName, type Context, type Draft, type Memory } from './answer.ts'
import type { VoiceBudget } from './budget.ts'
import { classify, consequential, turnRequest, VoiceScope, type Classified } from './classify.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { entrusting, goodbye, phraseClips, unanswered, written, type FillerGroup } from './fillers.ts'
import { listen, type Settle, type Turn } from './listen.ts'
import { modelConfig, type ModelConfig, type VoiceTransport } from './model_config.ts'
import { recording, recent, said, handoff, nod, question } from './record.ts'
import { cutMark, voicePlayer, type PlayedClip, type Purpose, type SpeechDecision } from './player.ts'
import { accepted, agentWork, currentStatus, called, mentioned, dropped, label, later, ledger, listProjects, namesOf, namedRequest, projectReply, recipientReply, self, snowflake, statusText, type Agent, type Answering, type Api, type Decision, type Job, type Project, type Receipts, type Speech, type Task, type Target } from './results.ts'
import { voiceTransport } from './transport.ts'
import { synthesize, type SpokenClip } from './tts.ts'

interface Binding extends Target {
  callId: string; generation: number; guildId: string; roomId: string; ownerId: string; ownerVerified: boolean; externalConsent: boolean
}
interface Ports {
  config?: ModelConfig; split?: boolean; lateMs?: number; budget: VoiceBudget; call: VoiceCall; api: Api; interaction: VoiceTransport['interaction']; speech: VoiceTransport['speech']
  jobs?: Job[]
  authorized(binding: Readonly<Binding>): boolean
  clip?(entry: PlayedClip): void
  changed?(): void
  prepared: Parameters<typeof listen>[2]
  failed(): void
}
type Search = { found: Promise<string | Memory[]>; late: Promise<unknown>; ms?: number }
type Preparation = { ref: string; sought?: Search; found?: Search; answer?: Draft; discard(): void; adopt(signal: AbortSignal): void }
type Instruction = Classified & { draft?: Preparation; foreground: Promise<string | undefined>; receipts: Receipts; unconfirmed?: boolean; project?: string; reasked?: boolean; grave: ReturnType<typeof consequential> }
const options = [['voice_approve', '승인'], ['voice_decline', '거절']].map(([key, label]) => ({ key, label, recommendation_percent: 50 }))
const stopped = new Error(dropped)
const unknown = '음성 요청을 보냈는지 확인 못 했어. 글방을 봐 줘. 다시 보내지는 않을게.'
const murmur = (text: string) => nod.test(text.replace(/(?:진행)?해(?:\s*줘)?[\s.!]*$/, ''))
const halt = /^\s*(그만|멈춰|멈추|조용|스톱|잠깐)/
const actions = ['research', 'work', 'approval', 'stop']

export function connectVoice(input: Binding, ports: Ports) {
  const binding = Object.freeze({ ...input })
  const { ownerId, generation, channelId, parentId, agentId, guildId, roomId, callId } = binding
  const { call, failed } = ports
  const { db } = ports.budget
  if (!callId || !agentId || ![ownerId, channelId, guildId, roomId, parentId ?? channelId].every(snowflake)) throw new Error('invalid voice binding')
  const scope = new VoiceScope(binding, ports.budget)
  const capability = randomBytes(32).toString('hex')
  const log = recording(db, callId, generation, ports.changed)
  const { reference } = log
  const config = modelConfig(ports.config)
  const clips = phraseClips(ports.budget)
  const savedClip = (text: string): SpokenClip | undefined => {
    const pcm16 = clips.read(text)
    if (pcm16) return { text, pcm16, stream: 'end', part: 'phrase' }
  }
  const cached = (text: string) => valid() ? savedClip(text)?.pcm16 : undefined
  const used = db.prepare("SELECT transcript FROM voice_log WHERE kind='filler' ORDER BY rowid").all().map(row => String(row.transcript).replace(cutMark, ''))
  let limiting = false
  const player = voicePlayer(call, cached, ports.lateMs, (text, kind, refs = [], title, rest) => {
    log.heard(text, kind, refs, title)
    if (kind === 'result' && yielding && rest?.trim()) unfinished.push({ text: rest, refs, title })
    if (kind === 'result' && !text.endsWith(cutMark)) work.told(refs, 'full')
  }, (kind, refs, purpose, answerRefs) => {
    log.first(kind, answerRefs, purpose)
    forget(rest => rest.refs === refs)
    work.sounded(kind, refs)
  }, { paused: log.paused, cancelled: refs => log.missed(refs, limiting ? 'rate-limit' : 'cancelled'), settled: log.pause, clip: ports.clip, used })
  let yielding = false, answers = 0
  const unfinished: { text: string; refs: string[]; title?: string; play?: ReturnType<typeof player.stream> }[] = []
  const forget = (covered: (rest: typeof unfinished[number]) => boolean) => unfinished.splice(0, Infinity, ...unfinished.filter(rest => !covered(rest)))
  function yieldTo(decision: SpeechDecision, settle: () => void) {
    if (decision === 'stop') forget(() => true)
    yielding = decision === 'continued'
    if (yielding) for (const { play } of unfinished) play?.cut()
    settle()
    yielding = false
  }
  async function answering(work: unknown) {
    answers++
    try { await work } catch { failed() } finally {
      if (!--answers && valid()) for (const rest of unfinished) if (!rest.play || rest.play.signal.aborted) {
        rest.play = player.stream(generation, ownerId, { kind: 'result', refs: rest.refs, title: rest.title, purpose: 'notice' })
        void say(rest.text, 'result', rest.play)
      }
    }
  }
  const speaker = { userId: ownerId, generation, text: '안내', confidence: 1 }
  function valid() {
    return joined && !left && scope.accepts(speaker) && ports.authorized(binding) === true
  }
  const jobs = ports.jobs ?? []
  const work = ledger(jobs, binding, read, db,
    (text, kind, refs, title, answerRefs, missed) => {
      if (missed && refs?.length) log.missed([refs[0]], missed)
      void say(text, kind, player.stream(generation, ownerId, { kind, refs, title, answerRefs,
        purpose: answerRefs?.length === 0 ? 'failure' : undefined }))
    }, player.idle, assign, received, log.missed, text => mentioned(text, agents))
  let agents: Agent[] = [], timer: NodeJS.Timeout | undefined
  let anchors: Memory[] = []
  let offered: Project[] | undefined

  function assign(job: Job, id: string) {
    job.agent = id
    job.to = id === 'auto' || id === agentId ? self : label(agents, id)
  }
  let joined = false, left = false, polling = false
  let speech = Promise.resolve(), sends: Promise<unknown> = speech
  const timed = db.prepare(`UPDATE voice_answers SET first_text_ms=?,first_clip_ms=?,requests=?,rejected=?,audio=? WHERE ref=?`)
  function request(path: string, body?: unknown, signal?: AbortSignal, before?: () => void) {
    const signals = [AbortSignal.timeout(path.endsWith('/handoff') ? 30_000 : 10_000)]
    if (!/\/(close|cancel|control|handoff|agents|bindings|decisions(?:\/[a-f0-9-]{36})?)$/.test(path)) {
      if (!valid()) throw new Error('expired call')
      if (path !== '/api/decision') signals.push(scope.signal)
    }
    if (signal) signals.push(signal)
    const headers = new Headers({ 'content-type': 'application/json' })
    if (path.startsWith('/api/decisions')) headers.set('x-agentdesk-decision-owner', capability)
    return ports.api(path, { method: body ? 'POST' : 'GET', headers, body: JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.any(signals) }, before)
  }
  async function read<T>(path: string, body?: object, before?: () => void): Promise<T> {
    const response = await request(path, body, undefined, before)
    if (!response.ok) {
      if (!body && response.status === 404) return null as T
      throw new Error(await response.text().catch(() => ''), { cause: response.status })
    }
    return JSON.parse(await response.text(), (key, value, context?: { source?: string }) =>
      typeof value === 'number' && key.endsWith('_id') ? context?.source : value)
  }
  const io: VoiceTransport = { interaction: ports.interaction, speech: ports.speech, decision: voiceTransport(request).decision }
  async function unheard(text: string, posted = false) {
    failed()
    const sent = posted || !!text && await send(text).then(() => true, () => false)
    replay(sent ? written : unanswered)
    if (!text && valid()) await send(unanswered)
  }
  function replay(text: string) {
    const play = player.stream(generation, ownerId, { kind: 'notice' }), saved = savedClip(text)
    if (saved && valid()) play(saved)
    play.close()
  }
  async function say(text: string, kind: Speech = 'notice', play = player.stream(generation, ownerId, { kind }), postOnFailure = true) {
    if (!valid()) return
    play.texted()
    const saved = kind !== 'result' && savedClip(text)
    if (saved) {
      play(saved)
      return play.close()
    }
    speech = speech.then(async () => {
      if (!valid() || play.signal.aborted) return
      try {
        const result = await synthesize(scope, speaker, text, io, { signal: play.signal, play(clip) { if (valid()) play({ ...clip, part: 'whole' }) } })
        if ('error' in result && valid() && !play.signal.aborted) {
          forget(rest => rest.play === play)
          if (play.purpose === 'answer') log.missed(play.refs, result.error)
          play.close()
          await (kind === 'progress' ? failed() : unheard(postOnFailure ? text : '', kind === 'result'))
        }
      } finally { if (valid()) play.close() }
    }).catch(failed)
    return speech
  }
  async function send(content: string) {
    const r = await read<{ ok: boolean; channel_id: string; message_id: string; bot: string }>(
      '/api/discord/send', { channel_id: channelId, content, bot: 'notify' })
    if (!r.ok || r.bot !== 'notify' || r.channel_id !== channelId || !snowflake(r.message_id)) throw new Error('no receipt')
  }
  function respond(job: Job, text: string, title?: string, purpose: Purpose = 'notice') {
    return say(text, 'reply', player.stream(generation, ownerId, { kind: 'reply', refs: [job.ref], title, purpose }))
  }
  function setName(job: Job, name: string, missing = false) {
    if (job.nameFrozen || !name) return
    const number = jobs.filter(other => other.request).indexOf(job) + 1
    job.name = jobs.some(other => other !== job && other.name === name) ? name + ' ' + number + '번' : name
    job.nameMissing = missing
    db.prepare('UPDATE voice_log SET title=? WHERE ref=?').run(job.name, job.ref)
  }
  function received(job: Job) {
    if (!job.request || job.agent === 'auto') return
    job.nameFrozen = true
    const starting = !!job.decision && job.state === 'running' && !job.started
    if (!valid() || job.acknowledged && !starting) return
    job.acknowledged = true
    if (starting) job.started = true
    if (job.halted || job.state === 'failed') return
    const own = job.to === self
    const title = (own ? '비서가 직접 맡음' : job.to + '에게 맡김') + ' · ' + job.name
    void respond(job, accepted(job) + (job.retained ? ' 앞 일이 끝나기를 기다리고 있어.' : ''), title, 'receipt')
  }
  const drop = (job: Job, result: string, state = 'refused') => work.fail(job, result, left && state === 'refused' ? 'held' : state)
  const endQuestion = (job: Job) => drop(job, '통화가 끝나서 보내지 않았어.')
  function which(job: Job, question: string) {
    if (left) return endQuestion(job)
    Object.assign(job, { state: 'asking', told: 'full' })
    void respond(job, question)
  }
  function askWho(job: Job) {
    const found = mentioned(job.request!, agents)
    if (found.length < 2) return which(job, '담당을 정하지 못했어. 누구한테 맡길까?')
    const names = found.map(agent => label(agents, agent.id)), same = new Set(names).size < names.length
    which(job, names.map((name, i) => same ? `${name}(${found[i].id})` : name).join(', ') + ' 중에 누구한테 맡길까?')
  }
  const finish = (work: Promise<void>) => (sends = Promise.allSettled([sends, work]), work)
  const requester = { from_agent_id: agentId, requester_channel_id: channelId, expect_reply: false, requester_key: db.prepare('SELECT key FROM voice_key').get()!.key }
  const deliver = (job: Job) => finish(handOver(job))
  async function handOver(job: Job) {
    const claim = db.prepare(`UPDATE voice_requests SET state='sending' WHERE ref=? AND content=? AND
      state IN ('ready','held') AND owner=? AND channel=? AND agent=?`)
    if (!claim.run(job.ref, job.content, ownerId, channelId, job.agent).changes) return
    const again = job.state === 'held'
    Object.assign(job, { state: 'sending', halted: false })
    try {
      const beforeSend = () => { if (job.halted) throw stopped }
      const submit = (to: string) => read<{ ok: boolean; reason?: string; to_agent_id: string; origin_id: string; turn_id: string; status?: string }>(
        `/api/agents/${encodeURIComponent(to)}/handoff`, { ...requester, prompt: job.content,
          routing_prompt: job.request, origin_id: job.ref, delegation: true }, beforeSend)
      let r = await submit(job.agent)
      if (job.agent === 'auto' && !r.ok) {
        if (job.halted) throw stopped
        if (r.reason === 'unlisted') {
          work.store(job, 'judging')
          return askWho(job)
        }
        if (r.reason === 'undecided') {
          assign(job, agentId)
          r = await submit(agentId)
        }
      }
      if (r.ok === false) return refuse(job, '받는 쪽에서 거절해서 보내지 않았어.')
      if (r.ok !== true || r.origin_id !== job.ref || !r.to_agent_id || r.to_agent_id === 'auto' ||
          job.agent !== 'auto' && job.agent !== r.to_agent_id) throw new Error('no receipt')
      assign(job, r.to_agent_id)
      if (job.state === 'sending') {
        job.turn = r.turn_id || undefined
        job.retained = r.status === 'queued'
        work.stage(job, 'sent')
      }
      if (job.halted) return void respond(job, await work.stop(job))
      received(job)
    } catch (error) {
      const status = error instanceof Error ? Number(error.cause) : 0
      if (error === stopped || status === 403 && String(error).includes('delegation_worker_cannot_delegate')) {
        if (job.halted) work.fail(job, dropped, 'declined')
        else work.stage(job, 'held')
        if (job.halted || !again) void respond(job, job.halted ? dropped : later)
        return
      }
      job.nameFrozen = true
      if (job.state !== 'sending') return
      const refused = status >= 400 && status < 500 && status !== 408
      if (refused) { drop(job, '받는 쪽에서 거절해서 시작하지 않았어.'); log.missed([job.ref], status === 429 ? 'rate-limit' : 'unanswered') }
      void respond(job, refused ? `${job.to === self ? '일을 시작하지' : job.to + '한테 보내지'} 못했어. 아직 아무한테도 맡기지 않았어.` : unknown)
      job.halted = undefined
      if (!refused || status === 429) failed()
    }
  }
  const conversation = (lines: ReturnType<typeof log.read>, asked: string[] = []) => lines.filter(x => !asked.includes(x.ref)).map(said)
  const memoryContext = (memories: Memory[], asked: string[]) => ({ memories, conversation: conversation(log.read(), asked) })
  const confirmed = (task: Task) => ['sent', 'running', 'done'].includes(task.state)
  const askingAssignees = (text: string, tasks: Task[]) =>
    /^(?:그럼|지금|각각|둘다|전부|모두|그일은|그작업은)*(?:누가맡았|누구(?:에게|한테)맡겼|담당(?:자)?(?:는|은|가|이)?누구)(?:어|니|나요|야|지|예요|어요)?$/.test(text.replace(/[\s,.!?？]/g, '')) &&
    tasks.some(confirmed) && !tasks.every(confirmed)
  function assignments(tasks: Task[]) {
    return tasks.map(task => {
      if (confirmed(task) && task.to && task.name)
        return task.name + (task.to === self ? ' 작업은 내가 맡았어.' : ' 작업은 ' + task.to + '한테 맡겼어.')
      const status = statusText([task])
      return task.name && task.state !== 'failed' ? task.name + ' 작업은 ' + status : status
    }).join(' ')
  }
  function prepareAnswer(turn: Turn, signal: AbortSignal, memory: boolean, { current, receipts }: ReturnType<typeof observeWork>, factLikely: boolean) {
    const cut = new AbortController(), answerCut = new AbortController(), abort = () => cut.abort()
    cut.signal.addEventListener('abort', () => answerCut.abort(), { once: true })
    signal.addEventListener('abort', abort, { once: true })
    const draft: Preparation = { ref: reference(turn), discard: abort, adopt(play) {
      signal.removeEventListener('abort', abort)
      if (play.aborted) abort()
      else play.addEventListener('abort', abort, { once: true })
    } }
    const prepare = (context: Context) => { draft.answer = draftAnswer(scope, turn, config, io, context, answerCut) }
    if (memory) {
      const search = draft.found = recall(turn, cut.signal)
      search.found = search.found.then(found => {
        if (typeof found !== 'string' && !cut.signal.aborted && valid() && scope.accepts(turn)) prepare(memoryContext(found, [reference(turn)]))
        return found
      })
    } else {
      const read = current(), { tasks, matches } = work.tasks(read ? read() : lastActive, receipts, turn.text)
      if (askingAssignees(turn.text, tasks) || matches?.length && !tasks.some(confirmed)) return
      prepare({ conversation: conversation(log.read()), tasks, tasks_unconfirmed: !read || undefined })
      const seek = () => { draft.sought ??= recall(turn, cut.signal, Date.now()) }
      if (factLikely) seek()
      else void draft.answer!.unknownFact.then(unknown => { if (unknown && !cut.signal.aborted && valid()) seek() })
    }
    return draft
  }
  function recall(u: Turn, signal: AbortSignal, since = u.endMs): Search {
    const started = Date.now()
    const search: Search = {
      late: new Promise(resolve => setTimeout(resolve, Math.max(0, Math.min(3200, since + 4000 - started)))),
      found: searchMemory(u, signal).finally(() => { search.ms = Date.now() - started }),
    }
    return search
  }
  async function searchMemory(u: Turn, signal: AbortSignal): Promise<string | Memory[]> {
    const unavailable = '지금은 기억을 확인할 수 없어.'
    try {
      const response = await request('/api/memory/recall', { agent_id: agentId, text: u.text, limit: 50 }, signal)
      if (!response.ok) return unavailable
      const { source, fragments } = await response.json() as { source?: unknown; fragments?: unknown }
      if (source !== 'memento' || !Array.isArray(fragments)) return unavailable
      const memories = [...fragments.flatMap(({ content, created_at }: { content?: unknown; created_at?: unknown }) =>
        typeof content === 'string' && content.trim() ? [{ content: content.trim(), saved_at: typeof created_at === 'string' ? created_at : undefined }] : []), ...anchors]
      return memories.length ? memories : fragments.length ? unavailable : '기억에서 찾지 못했어.'
    } catch { return unavailable }
  }
  async function serverStatus(text: string, signal: AbortSignal, { project, reasked }: Instruction) {
    const limit = AbortSignal.any([signal, AbortSignal.timeout(3200)])
    return currentStatus(text, agents, jobs, agentId, async <T>(path: string) => {
      const response = await request(path, undefined, limit)
      if (!response.ok) throw new Error('status unavailable')
      return await response.json() as T
    }, project, reasked ? undefined : projects => { if (!signal.aborted) offered = projects }).catch(() => undefined)
  }
  async function converse(u: Turn, instruction: Instruction, open?: Answering, fill?: FillerGroup, asked = [...open?.asked ?? [], reference(u)]) {
    const uncertain = actions.find(x => x === instruction.uncertain) ?? open?.uncertain
    let queued = false
    const stream = player.stream(generation, ownerId, { kind: 'reply', refs: asked }, fill && { group: fill, endMs: u.endMs })
    const play = Object.assign((clip: SpokenClip) => { if (valid()) { queued = true; stream(clip) } }, stream)
    const mine = work.begin({ asked, uncertain, play })
    const candidate = instruction.draft
    const ready = candidate?.ref === reference(u) && !!candidate.found === (instruction.intent === 'recall') ? candidate : undefined
    ready?.adopt(play.signal)
    async function compose(turn: Turn, context: Context, ready?: Draft, receipt?: string) {
      const result = await answer(scope, turn, config, io, play, ports.split, play.signal, context, () => {
        play.texted()
        if (valid()) for (const ref of asked) db.prepare('UPDATE voice_answers SET text_ms=?-end_ms WHERE ref=?').run(Date.now(), ref)
      }, ready, receipt)
      if (result.unknownFact) return result
      if (!left && result.audio !== 'ready') log.missed(asked, result.audio)
      if (!left) timed.run(result.firstTextMs ?? null, result.firstClipMs ?? null, result.requests, result.rejected, result.audio, asked.at(-1)!)
      return result
    }
    async function remember(turn: Turn, excluded: string[], search: Search, draft?: Preparation) {
      mine.recalling = true
      const wanted = () => valid() && scope.accepts(turn) && !play.signal.aborted
      await Promise.race([search.found, search.late])
      if (search.ms === undefined && wanted()) {
        play.texted()
        const looking = player.stream(generation, ownerId, { kind: 'progress', refs: [asked.at(-1)!] })
        play.signal.addEventListener('abort', () => { if (!left) looking.cut() }, { once: true })
        await say('아직 찾는 중이야.', 'progress', looking)
      }
      const found = await search.found
      if (!wanted()) return
      db.prepare('UPDATE voice_answers SET recall_ms=? WHERE ref=?').run(search.ms!, asked.at(-1)!)
      if (typeof found === 'string') return say(found, 'reply', play, false)
      const result = await compose(turn, memoryContext(found, excluded), draft?.answer)
      if (!valid() || play.signal.aborted || result.audio === 'ready') return
      play.close()
      return unheard('')
    }
    try {
      if (instruction.intent === 'recall') {
        if (!scope.accepts(u)) return
        return await remember(u, [reference(u)], ready?.found ?? recall(u, play.signal), ready)
      }
      if (instruction.agentStatus) {
        const text = await serverStatus(u.text, play.signal, instruction) ?? '지금은 확인할 수 없어.'
        return valid() && !play.signal.aborted ? await say(text, 'reply', play) : undefined
      }
      const active = await instruction.foreground
      if (!valid() || play.signal.aborted) return
      const lines = log.read()
      const text = lines.filter(l => asked.includes(l.ref)).map(l => l.text).join('\n')
      const { selected, group, current, ambiguous, tasks, matches } = work.tasks(active, instruction.receipts, text)
      if (askingAssignees(text, tasks)) return await say(assignments(tasks), 'reply', play)
      const receipt = tasks.some(confirmed) ? undefined : tasks.some(task => task.state === 'sending') ? unknown : statusText(tasks)
      if (instruction.intent === 'chat' && matches?.length && receipt !== undefined)
        return await say(receipt, 'reply', play)
      const askingStatus = instruction.intent === 'status'
      if (askingStatus && !tasks.length && !open) {
        const now = await serverStatus(u.text, play.signal, instruction)
        if (!valid() || play.signal.aborted) return
        if (now) return await say(now, 'reply', play)
      }
      const askingJobs = askingStatus || instruction.intent === 'chat' && !uncertain && (group || current)
      if ((askingJobs || matches?.length || instruction.intent === 'repeat') && !ambiguous) forget(rest => selected.some(job => rest.refs.includes(job.ref)))
      if (askingJobs && ambiguous && !open)
        return await say('어떤 일이야? 일 이름을 말해 줘.', 'reply', play)
      if (askingJobs && group && !open && tasks.length > 1) return work.tellGroup(mine, selected, tasks)
      const status = askingJobs && !open ? statusText(tasks) : undefined
      if (status && tasks.length === 1 && work.tell(mine, selected)) return
      if (status && (!tasks.some(task => task.to !== undefined) || tasks.length === 1 && tasks[0].state !== 'done'))
        return await say(status, 'reply', play)
      const context = { conversation: conversation(lines, asked), tasks,
        uncertain_intent: uncertain, tasks_unconfirmed: instruction.unconfirmed }
      const turn = { ...u, text }
      const result = await compose(turn, context, ready?.answer, receipt)
      if (!valid() || play.signal.aborted || result.audio === 'ready') return
      if (result.unknownFact) return await remember(turn, asked, (asked.length === 1 ? ready?.sought : undefined) ?? recall(turn, play.signal, Date.now()))
      if (status && result.firstClipMs === undefined) {
        if (!result.completed) { failed(); return await say(status, 'reply', play) }
        const saved = savedClip(status)
        if (saved) {
          failed()
          play(saved)
          return send(result.text)
        }
      }
      play.close()
      if (!uncertain) return unheard(result.completed ? result.text : '')
      failed()
      replay(unanswered)
    } finally {
      ready?.discard()
      if (!queued) work.end(mine)
      play.close()
    }
  }
  async function announce(job: Job, initial?: Decision) {
    const post = initial ?? await job.decision?.()
    if (!post?.ok || !valid() || !job.deferred) return
    const thread = post.publication === 'disabled' ? post.forum_thread_id : undefined
    const pending = !snowflake(thread)
    if (pending && !initial) return
    job.deferred = pending
    if (!pending) void respond(job, '이건 결정 글에 올려 뒀어.', '결정 글에 올림')
    else void respond(job, '결정 글을 올리는 중이야. 결정 포럼을 봐 줘.')
    const id = pending ? post.forum_id : thread
    if (snowflake(id)) await send(`음성 요청 확인 https://discord.com/channels/${guildId}/${id}`)
  }
  function refuse(job: Job, text: string, state = 'refused') {
    drop(job, text, state)
    void respond(job, text)
  }
  async function entrust(u: Turn, { intent, mixed, grave }: Instruction) {
    log.delegated(u)
    const text = u.text, ref = reference(u)
    const job = work.add({ ref, origin: ref, agent: '', to: '', request: text, content: '', state: 'judging', told: 'full' })
    const fallback = fallbackName(text, intent === 'research', jobs.filter(other => other.request).length)
    setName(job, fallback.name, fallback.missing)
    void taskName(scope, { ...speaker, text }, config, io).then(({ name }) => {
      if (valid() && !job.halted && !job.nameFrozen && job.state !== 'failed') setName(job, name)
    }).catch(failed)
    db.prepare(`INSERT OR IGNORE INTO voice_requests(ref,owner,channel,room,agent,content,state)
      VALUES(?,?,?,?,'',?,'judging')`).run(ref, ownerId, channelId, roomId, u.text)
    void say(entrusting, 'progress', player.stream(generation, ownerId, { kind: 'progress', refs: [reference(u)] }))
    const [list, judged] = await Promise.all([read<{ agents: Agent[] }>('/api/agents').catch(failed), grave(() => !job.halted)])
    if (job.state !== 'judging') return
    if (!list) return refuse(job, '에이전트 목록을 확인 못 해서 보내지 않았어.')
    agents = list.agents
    job.direct = !(judged ?? (intent !== 'research' || !!mixed))
    const found = called(text, agents)
    if (found.length > 1) return askWho(job)
    let worker = found[0]?.id ?? (job.direct ? 'auto' : agentId)
    if (!job.direct && !found.length) {
      const pick = await read<{ ok: boolean; reason?: string; to_agent_id?: string }>('/api/agents/auto/handoff', {
        ...requester, select_only: true, routing_prompt: u.text,
      }).catch(() => undefined)
      if (job.state !== 'judging') return
      if (!pick || pick.reason === 'unlisted') return askWho(job)
      if (pick.ok && pick.to_agent_id) worker = pick.to_agent_id
    }
    return submitJob(job, worker)
  }
  async function submitJob(job: Job, worker: string) {
    const { ref, direct } = job
    job.state = 'judging'
    assign(job, !direct && worker.trim() === 'auto' ? agentId : worker)
    const draft = turnRequest(job.request!, !direct)
    const lines = log.read()
    job.content = handoff(lines.slice(0, lines.findIndex(l => l.ref === ref)), draft.note, draft.request)
    if (job.content.length > 1200) return refuse(job, '요청이 너무 길어. 글로 남겨 줘.')
    const ready = db.prepare("UPDATE voice_requests SET agent=?,content=?,state=? WHERE ref=? AND state='judging'")
    if (!ready.run(job.agent, job.content, direct ? 'ready' : 'waiting', ref).changes) return
    Object.assign(job, { state: 'waiting', told: 'no' })
    if (direct) return deliver(job)
    try {
      const channel_id = job.agent === agentId ? channelId : (await read<{ bindings: { agentId: string; channelId: string | null }[] }>(
        '/api/discord/bindings')).bindings.find(b => b.agentId === job.agent)?.channelId
      if (job.halted) return
      if (!snowflake(channel_id)) return refuse(job, '담당 글방을 찾지 못해서 보내지 않았어.')
      job.halted = false
      const d = await read<Decision & { request_id: string }>('/api/decisions', {
        agent_id: job.agent, target: { channel_id }, ref, context: job.content, options,
        title: job.to === self ? '이 음성 요청을 실행할까요?' : `이 음성 요청을 ${job.to}에게 맡길까요?`,
      })
      job.nameFrozen = true
      if (!d.ok || !/^[a-f0-9-]{36}$/.test(d.request_id)) throw new Error('invalid decision')
      const path = '/api/decisions/' + d.request_id
      job.decision = action => action === 'close' ? read(path + '/close', { body: '통화에서 요청을 닫았습니다.' }) : read(path)
      job.origin = 'decision:' + d.request_id
      job.channels = [channel_id]
      db.prepare("UPDATE voice_requests SET decision=?,state='posted' WHERE ref=?").run(d.request_id, ref)
      if (job.halted) return void respond(job, await work.stop(job))
      job.deferred = true
      await announce(job, d)
    } catch (error) {
      if (!job.decision) refuse(job, '결정 글을 올렸는지 확인 못 했어. 결정 글 목록을 봐 줘.', 'expired')
      throw error
    }
  }
  async function accept(u: Turn, result: Instruction | 'clarify' | undefined, settle: Settle) {
    if (!valid()) return settle('stop')
    if (!result) return settle()
    const halted = halt.test(u.text)
    if (result === 'clarify') {
      settle(halted ? 'stop' : 'aside')
      return say('잘 못 들었어. 한 번만 다시 말해 줘.')
    }
    const { intent, uncertain } = result
    if (intent === 'not_for_me') return settle(result.silence === 'backchannel' ? 'backchannel' : 'aside')
    const stopping = intent === 'stop' || intent === 'stop_speaking' || (!!uncertain && halted)
    const taken = work.take(), open = stopping ? undefined : taken
    settle(stopping ? 'stop' : 'continued')
    if (uncertain === 'stop' || uncertain === 'stop_speaking') forget(() => true)
    if (intent === 'stop_speaking') return
    const asking = work.find('asking')
    if (asking) refuse(asking, '앞 요청은 담당을 정하지 못해서 보내지 않았어.')
    if (intent === 'stop') return finish(work.cancel(result.foreground, reference(u)))
    if (intent === 'recall') return converse(u, result, open)
    if (intent === 'status') return converse(u, result, open, 'check')
    if (intent === 'think') return converse(u, result, open, 'think')
    if (result.route === 'conversation') return converse(u, result, open, uncertain && (halted || uncertain === 'stop' || uncertain === 'stop_speaking') ? undefined : 'neutral')
    const owed = open && !open.uncertain ? work.begin({ asked: open.asked }) : undefined
    try {
      if (intent === 'approval') await say(work.find('waiting') ? '승인이나 거절은 결정 글에서 골라 줘.' : '지금 기다리는 결정은 없어. 맡길 일이 있으면 무슨 일인지 말해 줘.',
        'reply', player.stream(generation, ownerId, { kind: 'reply', refs: [reference(u)] }))
      else void finish(entrust(u, result)).catch(failed)
    } finally {
      if (owed && work.end(owed) && valid()) void converse(u, { ...result, intent: 'chat' }, owed, 'neutral', owed.asked).catch(failed)
    }
  }
  async function recipient(turn: Turn): Promise<Agent | ReturnType<typeof recipientReply> | 'cancel' | 'pause' | 'backchannel' | 'unavailable'> {
    if (!scope.accepts(turn)) return 'other'
    const text = turn.text.trim()
    if (/^(?:잠깐|조용)/.test(text)) return 'pause'
    if (/^(?:그만|멈춰|멈추|스톱)/.test(text) || /취소|^됐어[.!]*$|(?:하지|보내지|맡기지)\s*(?:마|말)/.test(text)) return 'cancel'
    const list = await read<{ agents: Agent[] }>('/api/agents').catch(failed)
    if (!list) return 'unavailable'
    agents = list.agents
    const found = called(text, agents, true)
    if (found.length === 1) return found[0]
    if (found.length) return 'retry'
    return nod.test(text) ? 'backchannel' : recipientReply(text)
  }
  function resolve(job: Job, turn: Turn, choice: Agent | 'cancel' | 'retry' | 'question') {
    work.take()
    log.delegated(turn)
    if (choice === 'cancel') return refuse(job, '앞 요청은 취소했어.', 'declined')
    if (choice === 'question') return which(job, '아직 담당을 정하지 못했어. 누구한테 맡길까?')
    if (choice === 'retry') {
      if (job.askedAgain) return refuse(job, '담당을 정하지 못해서 보내지 않았어.')
      job.askedAgain = true
      return which(job, '누구한테 맡길지 이름을 다시 말해 줘.')
    }
    void finish(submitJob(job, choice.id)).catch(failed)
  }
  function context() {
    const speaking = player.playing(), lines = log.read()
    const last = lines.findLast(l => l.role === 'user' || l.kind === 'reply' || l.kind === 'result')
    const asked = !!work.find('asking') || question.test(speaking) || (last?.role === 'assistant' && question.test(last.text))
    const waiting = work.waiting()
    const scene = { recent: recent(lines).map(said), opening: log.opening(), speaking: !!speaking, assistant_asked: asked, waiting_decision: waiting.length > 0, agents: [...new Set(agents.flatMap(namesOf))] }
    return { scene, key: JSON.stringify([work.find('asking')?.ref, offered?.map(({ id }) => id), scene, speaking, waiting.map(job => job.ref)]) }
  }
  let lastActive: string | undefined
  function observeWork(text: string) {
    let ready: (() => string | undefined) | undefined
    const pending = work.snapshot().then(read => ready = read, () => undefined)
    return { pending, current: () => ready, receipts: work.receipts(failed, text) }
  }
  type Observation = { foreground: ReturnType<typeof observeWork>; grave: Instruction['grave']; draft?: Preparation }
  async function decide(turn: Turn, signal: AbortSignal, observed?: Observation) {
    const { scene, key } = context()
    if (!valid() || signal.aborted) return { key: '' }
    const asking = work.find('asking')
    const choice = asking ? await recipient(turn) : 'other'
    if (choice !== 'other' && choice !== 'classify') return { key, choice, asking } as const
    if (!scene.opening && murmur(turn.text) && !scene.assistant_asked && (scene.speaking || !scene.waiting_decision)) return { key }
    if (!scope.accepts(turn)) return { key, result: 'clarify' as const }
    const seen: Observation = observed ?? {
      foreground: observeWork(turn.text),
      grave: consequential(scope, turn, io, signal),
    }
    const project = asking || !offered ? undefined : projectReply(turn.text, offered)
    if (project) {
      const result: Classified = { intent: 'status', route: 'direct', agentStatus: true }
      return { key, result, project, seen, ms: Date.now() - turn.endMs }
    }
    const result = await classify(scope, turn, io, scene, signal, action => namedRequest(turn.text, agents, action),
      () => {
        const seen = agentWork(turn.text, agents, jobs, agentId)
        return seen === 'none' && work.matching(turn.text)?.length ? 'ended' : seen
      })
    if (choice === 'classify' && result?.intent === 'chat' && result.uncertain !== 'stop' && result.uncertain !== 'stop_speaking')
      return { key, choice: 'retry', asking } as const
    const memory = result?.intent === 'recall'
    if (result && (!result.uncertain || result.uncertain === 'recall') && !observed && !signal.aborted && !scene.speaking && !work.busy() && valid()
        && (memory || result.route === 'conversation' && !seen.foreground.receipts.size))
      seen.draft = prepareAnswer(turn, signal, memory, seen.foreground, result.uncertain === 'recall')
    return { key, result, seen, ms: Date.now() - turn.endMs }
  }
  const receiveAudio = listen(ownerId, {
    playing: player.playing, failed,
    speech(userId, startMs) {
      if (userId !== ownerId) return
      const id = player.observe({ type: 'speechStart', userId, generation }, startMs)
      if (id !== undefined) return (decision = 'backchannel') => {
        work.speechDecision(decision)
        yieldTo(decision, () => player.speechDecision(generation, id, decision))
      }
    },
    record(turn) {
      if (turn.userId === ownerId && valid()) log.record(turn)
    },
    classify: (_, turn, signal) => decide(turn, signal),
    async accept(turn, guess, settle, signal) {
      if (!valid() || signal.aborted) return settle('stop')
      if (guess.key !== context().key && !(guess.choice && work.find('asking') === guess.asking)) guess = await decide(turn, signal, guess.seen)
      if (!valid() || signal.aborted) return settle('stop')
      const ms = guess.ms ?? Date.now() - turn.endMs
      const asking = work.find('asking')
      const changed = guess.key !== context().key, reasked = !!offered
      offered = undefined
      if (changed && !(guess.choice && asking === guess.asking)) {
        log.classify(turn, ms, 4)
        return settle('aside')
      }
      const choice = guess.choice
      if (asking && choice) {
        if (choice === 'backchannel') {
          log.classify(turn, ms, 1)
          return settle('backchannel')
        }
        if (choice === 'pause') {
          log.classify(turn, ms, 5)
          return settle('stop')
        }
        log.classify(turn, ms, 0, 2)
        settle(choice === 'cancel' ? 'stop' : 'continued')
        if (choice === 'unavailable') return refuse(asking, '에이전트 목록을 확인 못 해서 보내지 않았어.')
        return void answering(resolve(asking, turn, choice))
      }
      const result = guess.result
      if (!result || result === 'clarify' || result.intent === 'not_for_me')
        log.classify(turn, ms, !result || result !== 'clarify' && result.silence === 'backchannel' ? 1 : result === 'clarify' ? 2 : 3)
      else log.classify(turn, ms, result.intent === 'stop_speaking' ? 5 : 0, result.uncertain ? 1 : 2)
      const read = guess.seen?.foreground.current()
      const wait = result && result !== 'clarify' && (result.intent === 'stop' || result.intent === 'status')
      const observation = wait ? guess.seen!.foreground.pending : Promise.resolve(read)
      const foreground = observation.then(get => {
        if (get && valid()) return lastActive = get()
        if (!wait) return lastActive
      })
      void answering(accept(turn, result && result !== 'clarify'
        ? { ...result, project: guess.project, reasked, draft: guess.seen!.draft, foreground, receipts: guess.seen!.foreground.receipts, unconfirmed: !wait && !read || undefined, grave: guess.seen!.grave } : result, settle))
    },
  }, ports.prepared)

  async function poll() {
    if (polling || left || !joined) return
    if (!valid()) return leave()
    polling = true
    try {
      await work.poll(failed).catch(failed)
      for (const job of jobs) if (job.deferred && valid()) await announce(job).catch(failed)
      const kept = work.busy() ? undefined : work.find('held')
      if (kept && valid()) await deliver(kept)
    }
    finally { polling = false }
  }
  async function leave(limit = false) {
    if (left) return
    limiting = limit
    left = true
    clearInterval(timer)
    scope.leave()
    const event = { type: 'left', generation } as const
    const listening = receiveAudio(event)
    player.observe(event)
    await listening
    for (const job of jobs) if (job.state === 'asking') endQuestion(job)
    work.leave()
    await Promise.race([sends, new Promise(done => setTimeout(done, 30_000).unref())])
  }
  async function receive(event: VoiceEvent) {
    if (event.generation !== generation || left || (!joined && event.type !== 'joined')) return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) return leave()
    if (event.type === 'joined' && !joined) {
      joined = true
      if (!valid()) return leave()
      player.observe(event)
      void read<{ agents: Agent[] } | null>('/api/agents').then(list => { agents = list?.agents ?? [] }).catch(failed)
      void read<{ anchors: { text: string }[] } | null>(`/api/agents/${encodeURIComponent(agentId)}/anchors`)
        .then(found => { anchors = found?.anchors.map(({ text }) => ({ content: text })) ?? [] }).catch(failed)
      void listProjects(jobs, read)
      if (await receiveAudio(event) === false) throw new Error('voice models unavailable')
      if (!valid()) return leave()
      timer = setInterval(poll, 3000).unref()
      const debts = db.prepare("SELECT ref FROM recent_voice_requests WHERE state='sending' AND owner=? AND channel=? AND room=?")
      for (const { ref } of debts.all(ownerId, channelId, roomId))
        void send(unknown).then(() => db.prepare("UPDATE voice_requests SET state='unknown' WHERE ref=? AND state='sending'").run(ref)).catch(failed)
      return
    }
    if (!valid()) return leave()
    if (event.type === 'participant' && !event.present && event.userId === ownerId) return leave()
    if (event.type !== 'speechStart') player.observe(event)
    await receiveAudio(event)
  }
  return { receive, poll, leave, heard: log.heard, farewell() {
    if (!joined || left || !binding.ownerVerified || !binding.externalConsent) return
    const pcm16 = savedClip(goodbye)?.pcm16
    if (pcm16) return { generation, userId: ownerId, pcm16 }
  } }
}
