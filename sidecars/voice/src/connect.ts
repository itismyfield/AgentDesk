import { randomBytes } from 'node:crypto'
import { answer, taskName } from './answer.ts'
import type { VoiceBudget } from './budget.ts'
import { classify, consequential, turnRequest, VoiceScope, type Classified } from './classify.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { entrusting, goodbye, phraseClips, unanswered, written, type FillerGroup } from './fillers.ts'
import { listen, type Settle, type Turn } from './listen.ts'
import { modelConfig, type ModelConfig, type VoiceTransport } from './model_config.ts'
import { recording, recent, said, handoff, nod, question } from './record.ts'
import { cutMark, voicePlayer } from './player.ts'
import { called, dropped, label, later, ledger, namedRequest, self, snowflake, statusText, type Agent, type Answering, type Api, type Job, type Receipts, type Speech, type Target } from './results.ts'
import { voiceTransport } from './transport.ts'
import { synthesize, type SpokenClip } from './tts.ts'

interface Binding extends Target {
  callId: string; generation: number; guildId: string; roomId: string; ownerId: string; ownerVerified: boolean; externalConsent: boolean
}
interface Ports {
  config?: ModelConfig; split?: boolean; lateMs?: number; budget: VoiceBudget; call: VoiceCall; api: Api; interaction: VoiceTransport['interaction']; speech: VoiceTransport['speech']
  jobs?: Job[]
  authorized(binding: Readonly<Binding>): boolean
  changed?(): void
  prepared: Parameters<typeof listen>[2]
  failed(): void
}
type Instruction = Classified & { foreground: Promise<string | undefined>; receipts: Receipts; unconfirmed?: boolean; grave: ReturnType<typeof consequential> }
const options = [
  { key: 'voice_approve', label: '승인', recommendation_percent: 50 },
  { key: 'voice_decline', label: '거절', recommendation_percent: 50 },
]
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
    if (pcm16) return { text, pcm16, stream: 'end' }
  }
  const cached = (text: string) => valid() ? savedClip(text)?.pcm16 : undefined
  const used = db.prepare("SELECT transcript FROM voice_log WHERE kind='filler' ORDER BY rowid").all().map(row => String(row.transcript).replace(cutMark, ''))
  const player = voicePlayer(call, cached, ports.lateMs, (text, kind, refs = [], title) => {
    log.heard(text, kind, refs, title)
    if (kind === 'result' && !text.endsWith(cutMark)) work.told(refs, 'full')
  }, (kind, refs) => {
    log.first(kind, refs)
    work.sounded(kind, refs)
  }, { paused: log.paused, used })
  const speaker = { userId: ownerId, generation, text: '안내', confidence: 1 }
  function valid() {
    return joined && !left && scope.accepts(speaker) && ports.authorized(binding) === true
  }
  const work = ledger(ports.jobs ?? [], binding, read, db,
    (text, kind, refs, title) => { void say(text, kind, player.stream(generation, ownerId, { kind, refs, title })) }, player.idle, assign)
  let agents: Agent[] = [], timer: NodeJS.Timeout | undefined

  function assign(job: Job, id: string) {
    job.agent = id
    job.to = id === 'auto' || id === agentId ? self : label(agents, id)
  }
  let joined = false, left = false, polling = false
  let speech = Promise.resolve(), sends: Promise<unknown> = speech
  const timed = db.prepare(`UPDATE voice_answers SET first_text_ms=?,first_clip_ms=?,requests=?,rejected=?,audio=? WHERE ref=?`)
  function request(path: string, body?: unknown, signal?: AbortSignal, before?: () => void) {
    const signals = [AbortSignal.timeout(path.endsWith('/handoff') ? 30_000 : 10_000)]
    if (!/\/(close|cancel|control|handoff|agents|bindings|decisions)$/.test(path)) {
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
  async function say(text: string, kind: Speech = 'notice', play = player.stream(generation, ownerId, { kind })) {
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
        const result = await synthesize(scope, speaker, text, io, { signal: play.signal, play(clip) { if (valid()) play(clip) } })
        if ('error' in result && valid() && !play.signal.aborted) {
          play.close()
          await (kind === 'progress' ? failed() : unheard(text, kind === 'result'))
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
  function respond(job: Job, text: string, title?: string) {
    return say(text, 'reply', player.stream(generation, ownerId, { kind: 'reply', refs: [job.ref], title }))
  }
  const drop = (job: Job, result: string, state: string) => work.fail(job, result, left ? 'held' : state)
  function which(job: Job, question: string) {
    if (left) return drop(job, '누구한테 맡길지 정하지 못해서 보내지 않았어.', 'refused')
    Object.assign(job, { state: 'asking', told: 'full' })
    void respond(job, question)
  }
  const finish = (work: Promise<void>) => (sends = Promise.allSettled([sends, work]), work)
  const deliver = (job: Job) => finish(handOver(job))
  async function handOver(job: Job) {
    const claim = db.prepare(`UPDATE voice_requests SET state='sending' WHERE ref=? AND content=? AND
      state IN ('ready','held') AND owner=? AND channel=? AND agent=?`)
    if (!claim.run(job.ref, job.content, ownerId, channelId, job.agent).changes) return
    const again = job.state === 'held'
    Object.assign(job, { state: 'sending', halted: false })
    try {
      const requester_key = db.prepare('SELECT key FROM voice_key').get()!.key
      function beforeSend() {
        if (job.halted) throw stopped
        if (!job.request || job.name !== undefined || !valid()) return
        job.name = ''
        void taskName(scope, { ...speaker, text: job.request }, config, io).then(({ name }) => {
          if ((job.state === 'sending' || job.state === 'held') && !job.halted && valid()) job.name = name
        }).catch(failed)
      }
      const submit = (to: string) => read<{ ok: boolean; reason?: string; to_agent_id: string; origin_id: string; turn_id: string }>(
        `/api/agents/${encodeURIComponent(to)}/handoff`, { from_agent_id: agentId, requester_channel_id: channelId, prompt: job.content,
          routing_prompt: job.request, origin_id: job.ref, delegation: true, expect_reply: false, requester_key },
        beforeSend)
      let r = await submit(job.agent)
      if (job.agent === 'auto' && !r.ok) {
        if (job.halted) throw stopped
        if (r.reason === 'unlisted') {
          work.store(job, 'judging')
          return which(job, '목록에 없는 이름이야. 누구한테 맡길까?')
        }
        if (r.reason === 'undecided') {
          assign(job, agentId)
          r = await submit(agentId)
        }
      }
      if (!r.ok || r.origin_id !== job.ref || !r.to_agent_id || r.to_agent_id === 'auto' ||
          job.agent !== 'auto' && job.agent !== r.to_agent_id) throw new Error('no receipt')
      assign(job, r.to_agent_id)
      job.turn = r.turn_id
      work.sent(job)
      if (job.halted) return void respond(job, await work.stop(job))
      const own = job.to === self
      const title = (own ? '비서가 직접 맡음' : `${job.to}에게 맡김`) + (job.name ? ' · ' + job.name : '')
      const task = job.name ? job.name + (own ? ', ' : ' ') : ''
      void respond(job, own ? `${task}내가 직접 할게.` : `${job.to}한테 ${task}맡겼어.`, title)
    } catch (error) {
      const status = error instanceof Error ? Number(error.cause) : 0
      if (error === stopped || status === 403 && String(error).includes('delegation_worker_cannot_delegate')) {
        const kept = work.hold(job)
        if (!kept || !again) void respond(job, kept ? later : dropped)
        return
      }
      const refused = status >= 400 && status < 500
      if (refused) drop(job, '받는 쪽에서 거절해서 시작하지 않았어.', 'refused')
      void respond(job, refused ? `${job.to === self ? '일을 시작하지' : job.to + '한테 보내지'} 못했어. 아직 아무한테도 맡기지 않았어.` : unknown)
      job.halted = undefined
      failed()
    }
  }
  async function converse(u: Turn, instruction: Instruction, open?: Answering, fill?: FillerGroup, asked = [...open?.asked ?? [], reference(u)]) {
    const uncertain = actions.find(x => x === instruction.uncertain) ?? open?.uncertain
    const play = player.stream(generation, ownerId, { kind: 'reply', refs: asked }, fill && { group: fill, endMs: u.endMs })
    const mine = work.begin({ asked, uncertain, play })
    let queued = false
    const speak = (clip: SpokenClip) => { if (valid()) { queued = true; play(clip) } }
    try {
      const active = await instruction.foreground
      if (!valid() || play.signal.aborted) return
      const tasks = work.tasks(active, instruction.intent === 'status' ? instruction.receipts : undefined)
      const status = instruction.intent === 'status' && !open ? statusText(tasks) : undefined
      if (status && tasks.length === 1 && work.tell(mine)) return
      if (status && (!tasks.some(task => task.to !== undefined) || tasks.length === 1 && tasks[0].state === 'running'))
        return await say(status, 'reply', play)
      const lines = log.read()
      const text = lines.filter(l => asked.includes(l.ref)).map(l => l.text).join('\n')
      const context = { conversation: lines.filter(x => !asked.includes(x.ref)).map(said), tasks,
        uncertain_intent: uncertain, tasks_unconfirmed: instruction.unconfirmed }
      const result = await answer(scope, { ...u, text }, config, io, speak, ports.split, play.signal, context, () => {
        play.texted()
        if (valid()) for (const ref of asked) db.prepare('UPDATE voice_answers SET text_ms=?-end_ms WHERE ref=?').run(Date.now(), ref)
      })
      if (!left) timed.run(result.firstTextMs ?? null, result.firstClipMs ?? null, result.requests, result.rejected, result.audio, asked.at(-1)!)
      if (!valid() || play.signal.aborted || result.audio === 'ready') return
      if (status && result.firstClipMs === undefined) {
        if (!result.completed) { failed(); return await say(status, 'reply', play) }
        const saved = savedClip(status)
        if (saved) {
          failed()
          speak(saved)
          return send(result.text)
        }
      }
      play.close()
      if (!uncertain) return unheard(result.completed ? result.text : '')
      failed()
      replay(unanswered)
    } finally {
      if (!queued) work.end(mine)
      play.close()
    }
  }
  const deferred = new Map<Job, string>()
  async function announce(job: Job, thread?: string, forum?: string) {
    if (!valid() || job.state !== 'waiting') return
    if (snowflake(thread)) void respond(job, '이건 결정 글에 올려 뒀어.', '결정 글에 올림')
    else void respond(job, '결정 글을 올리는 중이야. 결정 포럼을 봐 줘.')
    const id = thread ?? forum
    if (snowflake(id)) await send(`음성 요청 확인 https://discord.com/channels/${guildId}/${id}`)
  }
  async function entrust(u: Turn, { intent, mixed, grave }: Instruction) {
    const asking = work.find('asking'), action = intent === 'research' || intent === 'work', lines = log.read()
    const text = [asking?.request, action || !asking ? u.text : ''].filter(Boolean).join('\n')
    const job: Job = asking ?? work.add({ ref: reference(u), origin: reference(u), agent: '', to: '', request: u.text, content: '', state: 'judging', told: 'full' })
    const { ref } = job
    job.state = 'judging'
    db.prepare(`INSERT OR IGNORE INTO voice_requests(ref,owner,channel,room,agent,content,state)
      VALUES(?,?,?,?,'',?,'judging')`).run(ref, ownerId, channelId, roomId, u.text)
    void say(entrusting, 'progress', player.stream(generation, ownerId, { kind: 'progress', refs: [reference(u)] }))
    const [list, judged] = await Promise.all([read<{ agents: Agent[] }>('/api/agents').catch(failed), action && grave(() => !job.halted)])
    if (job.state !== 'judging') return
    function refuse(text: string) {
      drop(job, text, 'refused')
      void respond(job, text)
    }
    if (!list) return refuse('에이전트 목록을 확인 못 해서 보내지 않았어.')
    agents = list.agents
    const direct = !(judged ?? (intent !== 'research' || !!mixed)) && job.direct !== false
    const found = asking ? called(u.text, asking.choices ?? agents, true) : called(u.text, agents)
    let worker = found[0]?.id ?? (direct ? 'auto' : agentId)
    job.direct = direct
    if (!direct && !found.length) {
      const pick = await read<{ ok: boolean; reason?: string; to_agent_id?: string }>('/api/agents/auto/handoff', {
        from_agent_id: agentId, requester_channel_id: channelId, requester_key: db.prepare('SELECT key FROM voice_key').get()!.key,
        select_only: true, routing_prompt: u.text, expect_reply: false,
      }).catch(() => undefined)
      if (job.state !== 'judging') return
      if (pick?.reason === 'unlisted') return which(job, '목록에 없는 이름이야. 누구한테 맡길까?')
      if (pick?.ok && pick.to_agent_id) worker = pick.to_agent_id
    }
    if (found.length > 1) {
      job.choices = found
      const names = found.map(agent => label(agents, agent.id)), same = new Set(names).size < names.length
      return which(job, names.map((name, i) => same ? `${name}(${found[i].id})` : name).join(', ') + ' 중에 누구한테 맡길까?')
    }
    assign(job, !direct && worker.trim() === 'auto' ? agentId : worker)
    const draft = turnRequest(text, !direct)
    job.content = handoff(lines.filter(l => l.ref !== ref && l.ref !== reference(u)), draft.note, draft.request)
    if (job.content.length > 1200) {
      drop(job, '요청이 너무 길어서 보내지 않았어.', 'refused')
      return void say('요청이 너무 길어. 글로 남겨 줘.')
    }
    const ready = db.prepare("UPDATE voice_requests SET agent=?,content=?,state=? WHERE ref=? AND state='judging'")
    if (!ready.run(job.agent, job.content, direct ? 'ready' : 'waiting', ref).changes) return
    Object.assign(job, { state: 'waiting', told: 'no' })
    if (direct) return deliver(job)
    try {
      const channel_id = job.agent === agentId ? channelId : (await read<{ bindings: { agentId: string; channelId: string | null }[] }>(
        '/api/discord/bindings')).bindings.find(b => b.agentId === job.agent)?.channelId
      if (job.halted) return
      if (!snowflake(channel_id)) return refuse('담당 글방을 찾지 못해서 보내지 않았어.')
      job.halted = false
      const d = await read<{ ok: boolean; request_id: string; publication: string; forum_thread_id?: string; forum_id?: string }>('/api/decisions', {
        agent_id: job.agent, target: { channel_id }, ref, context: job.content, options,
        title: job.to === self ? '이 음성 요청을 실행할까요?' : `이 음성 요청을 ${job.to}에게 맡길까요?`,
      })
      if (!d.ok || !/^[a-f0-9-]{36}$/.test(d.request_id)) throw new Error('invalid decision')
      const path = '/api/decisions/' + d.request_id
      job.close = () => read(path + '/close', { body: '통화에서 요청을 닫았습니다.' })
      job.origin = 'decision:' + d.request_id
      job.channels = [channel_id]
      db.prepare("UPDATE voice_requests SET decision=?,state='posted' WHERE ref=?").run(d.request_id, ref)
      if (job.halted) return void respond(job, await work.stop(job))
      const thread = d.publication === 'disabled' ? d.forum_thread_id : undefined
      if (!thread) deferred.set(job, path)
      await announce(job, thread, d.forum_id)
    } catch (error) {
      if (!job.close) {
        work.fail(job, '결정 글을 올렸는지 확인 못 했어. 결정 글 목록을 봐 줘.', 'expired')
        void respond(job, job.result!)
      }
      throw error
    }
  }
  async function accept(u: Turn, result: Instruction | 'clarify' | undefined, settle: Settle) {
    if (!valid()) return settle('stop')
    if (!result) return settle()
    const halted = halt.test(u.text)
    if (result === 'clarify') {
      settle(halted ? 'stop' : 'backchannel')
      return say('잘 못 들었어. 한 번만 다시 말해 줘.')
    }
    const { intent, uncertain } = result
    if (intent === 'not_for_me') return settle()
    const stopping = intent === 'stop' || intent === 'stop_speaking' || (!!uncertain && halted)
    const taken = work.take(), open = stopping ? undefined : taken
    settle(stopping ? 'stop' : 'continued')
    const asking = work.find('asking')
    const resolved = !stopping && !!asking && called(u.text, asking.choices ?? agents, true).length === 1
    if (asking && !resolved) work.fail(asking, '누구한테 맡길지 정하지 못해서 보내지 않았어.', 'refused')
    if (intent === 'stop_speaking') return
    if (intent === 'stop') return finish(work.cancel(result.foreground))
    if (!resolved && intent === 'status') return converse(u, result, open, 'check')
    if (!resolved && intent === 'think') return converse(u, result, open, 'think')
    if (!resolved && result.route === 'conversation') return converse(u, result, open, uncertain && (halted || uncertain === 'stop' || uncertain === 'stop_speaking') ? undefined : 'neutral')
    const owed = open && !open.uncertain ? work.begin({ asked: open.asked }) : undefined
    try {
      if (!resolved && intent === 'approval') await say(work.find('waiting') ? '승인이나 거절은 결정 글에서 골라 줘.' : '지금 기다리는 결정은 없어. 맡길 일이 있으면 무슨 일인지 말해 줘.', 'reply')
      else void finish(entrust(u, result)).catch(failed)
    } finally {
      if (owed && work.end(owed) && valid()) void converse(u, { ...result, intent: 'chat' }, owed, 'neutral', owed.asked).catch(failed)
    }
  }
  function context() {
    const speaking = player.playing(), lines = log.read()
    const last = lines.findLast(l => l.role === 'user' || l.kind === 'reply' || l.kind === 'result')
    const asked = !!work.find('asking') || question.test(speaking) || (last?.role === 'assistant' && question.test(last.text))
    const waiting = work.waiting()
    const scene = { recent: recent(lines).map(said), opening: log.opening(), speaking: !!speaking, assistant_asked: asked, waiting_decision: waiting.length > 0, agents: [...new Set(agents.flatMap(agent => [agent.name_ko, agent.name, agent.id]).filter(name => name != null))] }
    return { scene, key: JSON.stringify([scene, speaking, waiting.map(job => job.ref)]) }
  }
  let lastActive: string | undefined
  function observeWork() {
    let ready: (() => string | undefined) | undefined
    const pending = work.snapshot().then(read => ready = read, () => undefined)
    return { pending, current: () => ready, receipts: work.receipts(failed) }
  }
  async function decide(turn: Turn, signal: AbortSignal, observed?: { foreground: ReturnType<typeof observeWork>; grave: Instruction['grave'] }) {
    const { scene, key } = context()
    if (!valid() || signal.aborted) return { key: '' }
    if (!scene.opening && murmur(turn.text) && !scene.assistant_asked && (scene.speaking || !scene.waiting_decision)) return { key }
    if (!scope.accepts(turn)) return { key, result: 'clarify' as const }
    const seen = observed ?? { foreground: observeWork(), grave: consequential(scope, turn, io, signal) }
    const result = await classify(scope, turn, io, scene, signal, action => namedRequest(turn.text, agents, action))
    return { key, result, seen, ms: Date.now() - turn.endMs }
  }
  const receiveAudio = listen(ownerId, {
    playing: player.playing, failed,
    speech(userId) {
      if (userId !== ownerId) return
      const id = player.observe({ type: 'speechStart', userId, generation })
      if (id !== undefined) return (decision = 'backchannel') => {
        work.speechDecision(decision)
        player.speechDecision(generation, id, decision)
      }
    },
    record(turn) {
      if (turn.userId === ownerId && valid()) log.record(turn)
    },
    classify: (_, turn, signal) => decide(turn, signal),
    async accept(turn, guess, settle, signal) {
      if (!valid() || signal.aborted) return settle('stop')
      if (guess.key !== context().key) guess = await decide(turn, signal, guess.seen)
      if (!valid() || signal.aborted) return settle('stop')
      const ms = guess.ms ?? Date.now() - turn.endMs
      if (guess.key !== context().key) { log.classify(turn, ms, 4); settle(); return failed() }
      const result = guess.result
      if (!result || result === 'clarify' || result.intent === 'not_for_me')
        log.classify(turn, ms, !result ? 1 : result === 'clarify' ? 2 : 3)
      else log.classify(turn, ms, result.intent === 'stop_speaking' ? 5 : 0, result.uncertain ? 1 : 2)
      const read = guess.seen?.foreground.current()
      const wait = result && result !== 'clarify' && (result.intent === 'stop' || result.intent === 'status')
      const observation = wait ? guess.seen!.foreground.pending : Promise.resolve(read)
      const foreground = observation.then(get => {
        if (get && valid()) return lastActive = get()
        if (!wait) return lastActive
      })
      void accept(turn, result && result !== 'clarify'
        ? { ...result, foreground, receipts: guess.seen!.foreground.receipts, unconfirmed: !wait && !read || undefined, grave: guess.seen!.grave } : result, settle).catch(failed)
    },
  }, ports.prepared)

  async function poll() {
    if (polling || left || !joined) return
    if (!valid()) return leave()
    polling = true
    try {
      await work.poll(failed).catch(failed)
      for (const [job, path] of deferred) {
        deferred.delete(job)
        if (job.state !== 'waiting') continue
        const post = await read<{ publication: string; forum_thread_id?: string }>(path).catch(failed)
        if (post && post.publication === 'disabled' && snowflake(post.forum_thread_id)) await announce(job, post.forum_thread_id).catch(failed)
      }
      const kept = work.busy() ? undefined : work.find('held')
      if (kept && valid()) await deliver(kept)
    }
    finally { polling = false }
  }
  async function leave() {
    if (left) return
    left = true
    clearInterval(timer)
    scope.leave()
    const event = { type: 'left', generation } as const
    const listening = receiveAudio(event)
    player.observe(event)
    await listening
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
      if (await receiveAudio(event) === false) throw new Error('voice models unavailable')
      if (!valid()) return leave()
      void read<{ agents: Agent[] } | null>('/api/agents').then(list => { agents = list?.agents ?? [] }).catch(failed)
      timer = setInterval(poll, 3000).unref()
      const debts = db.prepare("SELECT ref FROM recent_voice_requests WHERE state='sending' AND owner=? AND channel=?")
      for (const { ref } of debts.all(ownerId, channelId))
        void send(unknown).then(() => db.prepare("UPDATE voice_requests SET state='unknown' WHERE ref=?").run(ref)).catch(failed)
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
