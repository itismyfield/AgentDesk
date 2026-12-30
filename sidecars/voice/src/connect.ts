import { randomBytes } from 'node:crypto'
import { answer } from './answer.ts'
import type { VoiceBudget } from './budget.ts'
import { classify, turnRequest, VoiceScope, type Classified } from './classify.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { goodbye, notice, phraseClips, unanswered, written, type FillerGroup } from './fillers.ts'
import { listen, type Settle, type Turn } from './listen.ts'
import { modelConfig, type ModelConfig, type VoiceTransport } from './model_config.ts'
import { recording, recent, said, handoff } from './record.ts'
import { cutMark, voicePlayer } from './player.ts'
import { brief, called, dropped, label, later, ledger, self, snowflake, statusText, type Agent, type Answering, type Api, type Job, type Speech, type Target } from './results.ts'
import { voiceTransport } from './transport.ts'
import { synthesize, type SpokenClip } from './tts.ts'

interface Binding extends Target {
  callId: string; generation: number; guildId: string; ownerId: string; ownerVerified: boolean; externalConsent: boolean
}
interface Ports {
  config?: ModelConfig; split?: boolean; lateMs?: number; budget: VoiceBudget; call: VoiceCall; api: Api; interaction: VoiceTransport['interaction']; speech: VoiceTransport['speech']
  jobs?: Job[]
  authorized(binding: Readonly<Binding>): boolean
  changed?(): void
  noticeDropped?(reason: string): void
  prepared: Parameters<typeof listen>[2]
  failed(): void
}
type Play = ReturnType<ReturnType<typeof voicePlayer>['stream']>
type Instruction = Classified & { foreground: Promise<string | undefined>; unconfirmed?: boolean }
type Decision = {
  ok: boolean; multiple: boolean; expires_at?: string
  request_id: string; ref: string; agent_id: string; target_channel_id: string; logical_channel_id: string
  record_only: boolean; recipient?: string; context: string; publication: string; forum_thread_id?: string
  lifecycle: string; closed_at: string | null; selected_option: number | null; selected_options: number[] | null
  options: { label: string }[]
}
const options = ['승인', '거절'].map(label => ({ label, recommendation_percent: 50 }))
const stopped = new Error(dropped)
const unknown = '음성 요청을 보냈는지 확인 못 했어. 글방을 봐 줘. 다시 보내지는 않을게.'
const murmur = /^\s*(?:(?:응|네|예|그래|으?음|어|아하?|오|와|흠|맞아|좋아|알았어|알겠어|그렇지|그렇구나|그렇네|콜록)[\s,.!~…]*)+(?:(?:진행)?해(?:\s*줘)?[\s.!]*)?$/
const halt = /^\s*(그만|멈춰|멈추|조용|스톱|잠깐)/
const actions = ['research', 'work', 'approval', 'stop']

export function connectVoice(input: Binding, ports: Ports) {
  const binding = Object.freeze({ ...input })
  const { ownerId, generation, channelId, parentId, agentId, guildId, callId } = binding
  const { call, failed } = ports
  const { db } = ports.budget
  if (!callId || !agentId || ![ownerId, channelId, guildId, parentId ?? channelId].every(snowflake)) throw new Error('invalid voice binding')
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
  const player = voicePlayer(call, cached, ports.lateMs, (text, kind, refs = []) => {
    log.heard(text, kind, refs)
    if (kind === 'result' && !text.endsWith(cutMark)) work.told(refs, 'full')
  }, (kind, refs) => {
    log.first(kind, refs)
    work.sounded(kind, refs)
  }, { paused: log.paused, noticeDropped: ports.noticeDropped, used })
  const speaker = { userId: ownerId, generation, text: '안내', confidence: 1 }
  function valid() {
    return joined && !left && scope.accepts(speaker) && ports.authorized(binding) === true
  }
  const work = ledger(ports.jobs ?? [], binding, read, db,
    (text, kind, refs) => { void say(text, kind, player.stream(generation, ownerId, { kind, refs })) }, player.idle, assign)
  const plays = new WeakMap<Job, Play>()
  let agents: Agent[] = [], timer: NodeJS.Timeout | undefined

  function assign(job: Job, id: string) {
    job.agent = id
    job.to = id === 'auto' || id === agentId ? self : label(agents, id)
  }
  let joined = false, left = false, polling = false
  let speech = Promise.resolve(), sends: Promise<unknown> = speech, stops = 0
  const timed = db.prepare(`UPDATE voice_answers SET first_text_ms=?,first_clip_ms=?,requests=?,rejected=?,audio=? WHERE ref=?`)
  function request(path: string, body?: unknown, signal?: AbortSignal, before?: () => void) {
    const signals = [AbortSignal.timeout(path.endsWith('/handoff') ? 30_000 : 10_000)]
    if (!/\/(close|cancel)$/.test(path)) {
      if (!valid()) throw new Error('expired call')
      if (!path.endsWith('/handoff')) signals.push(scope.signal)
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
    if (kind === 'intro' || kind === 'arrival') {
      try { await call.waitForSend?.(AbortSignal.any([play.signal, AbortSignal.timeout(5000)])) }
      catch {
        if (!play.signal.aborted) { play.cut('send-not-ready'); failed() }
        return
      }
      if (play.signal.aborted || !valid()) return
    }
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
          if (kind === 'intro' || kind === 'arrival') ports.noticeDropped?.(kind + ':synthesis:' + result.error)
          play.close()
          await (kind === 'progress' || kind === 'intro' || kind === 'arrival' ? failed() : unheard(text, kind === 'result'))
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
  function respond(job: Job, text: string) {
    const play = job.halted ? undefined : plays.get(job)
    plays.delete(job)
    return say(text, 'reply', play ?? player.stream(generation, ownerId, { kind: 'reply', refs: [job.ref] }))
  }
  const finish = (work: Promise<void>) => (sends = Promise.allSettled([sends, work]), work)
  const deliver = (job: Job) => finish(handOver(job))
  async function handOver(job: Job) {
    if (!valid()) return
    const claim = db.prepare(`UPDATE voice_requests SET state='sending' WHERE ref=? AND content=? AND
      decision IS ? AND state IN ('waiting','held') AND owner=? AND channel=? AND agent=?`)
    if (!claim.run(job.ref, job.content, job.decision ?? null, ownerId, channelId, job.agent).changes) return plays.get(job)?.close()
    const again = job.state === 'held'
    Object.assign(job, { state: 'sending', halted: false })
    try {
      const requester_key = db.prepare('SELECT key FROM voice_key').get()!.key
      const submit = (to: string) => read<{ ok: boolean; reason?: string; to_agent_id: string; origin_id: string; turn_id: string }>(
        `/api/agents/${encodeURIComponent(to)}/handoff`, { from_agent_id: agentId, requester_channel_id: channelId, prompt: job.content,
          routing_prompt: to === 'auto' ? job.name : undefined, origin_id: job.ref, delegation: true, expect_reply: false, requester_key },
        () => { if (job.halted) throw stopped })
      let r = await submit(job.agent)
      if (job.agent === 'auto' && !r.ok) {
        if (job.halted) throw stopped
        if (!valid()) return work.fail(job, dropped, 'declined')
        if (r.reason === 'unlisted') {
          work.store(job, 'unlisted')
          Object.assign(job, { state: 'asking', decision: undefined, announced: false, told: 'full' })
          return void respond(job, '목록에 없는 이름이야. 누구한테 맡길까?')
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
      const asked = brief(job.name, label(agents, job.agent))
      void respond(job, job.to === self ? `${asked}, 하는 건 내가 직접 ${job.direct ? '찾아볼게' : '할게'}.` : `${job.to}한테 ${asked}, 하고 맡겼어.`)
    } catch (error) {
      const status = error instanceof Error ? Number(error.cause) : 0
      if (error === stopped || status === 403 && String(error).includes('delegation_worker_cannot_delegate')) {
        const kept = work.hold(job)
        if (!kept || !again) void respond(job, kept ? later : dropped)
        return
      }
      const refused = status >= 400 && status < 500
      if (refused) work.fail(job, '받는 쪽에서 거절해서 시작하지 않았어.', 'refused')
      void respond(job, refused ? `${job.to === self ? '일을 시작하지' : job.to + '한테 보내지'} 못했어. 아직 아무한테도 맡기지 않았어.` : unknown)
      job.halted = undefined
      failed()
    }
  }
  async function close(job: Job) {
    work.fail(job, '결정 글이 닫혀서 시작하지 않았어.', 'expired')
    if (job.decision) await read('/api/decisions/' + job.decision + '/close', { body: '통화에서 요청을 닫았습니다.' })
  }
  async function approval(p: Job) {
    if (!p.decision) return
    const d = await read<Decision>('/api/decisions/' + p.decision)
    if (!valid() || p.state !== 'waiting' || d?.request_id !== p.decision || d.ref !== p.ref || d.context !== p.content ||
        d.agent_id !== agentId || d.target_channel_id !== channelId || d.logical_channel_id !== (parentId ?? channelId) ||
        !d.ok || d.record_only !== true || d.multiple !== false || d.recipient != null || d.expires_at != null ||
        d.options?.length !== 2 || options.some((o, i) => d.options[i]?.label !== o.label)) return
    if (d.publication === 'post_failed') {
      await close(p)
      return respond(p, '확인 글을 못 올렸어.')
    }
    if (d.publication !== 'disabled') return
    if (d.lifecycle === 'closed') {
      plays.get(p)?.close(); plays.delete(p)
      if (d.closed_at === null && d.selected_option === 1 && d.selected_options?.length === 1 && d.selected_options[0] === 1)
        await deliver(p)
      else work.fail(p, '승인하지 않아서 시작하지 않았어.', 'declined')
    } else if (!p.announced && d.lifecycle === 'open' && d.selected_option === null && snowflake(d.forum_thread_id)) {
      p.announced = true
      void respond(p, '방금 말한 일은 네가 골라 줘야 시작해. 결정 글에서 승인하거나 거절해 줘.')
      await send('음성 요청 확인 https://discord.com/channels/' + guildId + '/' + d.forum_thread_id)
    }
  }
  async function converse(u: Turn, instruction: Instruction, open?: Answering, fill?: FillerGroup, asked = [...open?.asked ?? [], reference(u)]) {
    const uncertain = actions.find(x => x === instruction.uncertain) ?? open?.uncertain
    const play = player.stream(generation, ownerId, { kind: 'reply', refs: asked }, fill && { group: fill, endMs: u.endMs })
    const mine = work.begin({ asked, uncertain, play })
    let queued = false
    const speak = (clip: SpokenClip) => { if (valid()) { queued = true; play(clip) } }
    try {
      const tasks = work.tasks(await instruction.foreground)
      if (!valid() || play.signal.aborted) return
      const status = instruction.intent === 'status' && !open ? statusText(tasks) : undefined
      if (status && !tasks.some(task => task.name)) return await say(status, 'reply', play)
      const lines = log.read()
      const text = lines.filter(l => asked.includes(l.ref)).map(l => l.text).join('\n')
      const context = { conversation: lines.filter(x => !asked.includes(x.ref)).map(said), tasks,
        recording_policy: notice, uncertain_intent: uncertain, tasks_unconfirmed: instruction.unconfirmed }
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
  async function entrust(u: Turn, result: Classified) {
    if (work.find('waiting')) return say('아직 고르지 않은 결정 글이 있어. 그것부터 골라 주고 새 일은 다시 말해 줘.', 'reply')
    const asking = work.find('asking'), before = stops
    const action = result.intent === 'research' || result.intent === 'work'
    const direct = (!action || result.route === 'direct') && asking?.direct !== false
    const text = [asking?.name, action || !asking ? u.text : ''].filter(Boolean).join('\n')
    const draft = turnRequest(scope, { ...u, text }, { intent: 'work', route: direct ? 'direct' : 'approval-draft' })
    if (!draft) return
    try { agents = (await read<{ agents: Agent[] }>('/api/agents')).agents } catch {
      failed()
      if (asking) work.fail(asking, '에이전트 목록을 확인 못 해서 보내지 않았어.', 'refused')
      return say('에이전트 목록을 확인 못 해서 보내지 않았어.', 'reply')
    }
    if (!valid()) return
    const found = asking ? called(u.text, asking.choices ?? agents, true) : called(u.text, agents)
    let worker = found[0]?.id ?? (direct ? 'auto' : agentId)
    let unlisted = false
    if (!direct && !found.length && before === stops) {
      const pick = await read<{ ok: boolean; reason?: string; to_agent_id?: string }>('/api/agents/auto/handoff', {
        from_agent_id: agentId, requester_channel_id: channelId, requester_key: db.prepare('SELECT key FROM voice_key').get()!.key,
        select_only: true, routing_prompt: u.text, expect_reply: false,
      }).catch(() => undefined)
      if (!valid()) return
      unlisted = pick?.reason === 'unlisted'
      if (pick?.ok && pick.to_agent_id) worker = pick.to_agent_id
    }
    if (before !== stops) return say(dropped, 'reply')
    const job: Job = asking ?? work.add({ ref: reference(u), origin: reference(u), agent: '', to: '', name: u.text, content: '', state: 'asking', told: 'full' })
    job.direct = direct
    if (unlisted) return say('목록에 없는 이름이야. 누구한테 맡길까?', 'reply')
    if (found.length > 1) {
      job.choices = found
      const names = found.map(agent => label(agents, agent.id)), same = new Set(names).size < names.length
      return say(names.map((name, i) => same ? `${name}(${found[i].id})` : name).join(', ') + ' 중에 누구한테 맡길까?', 'reply')
    }
    const { ref } = job
    assign(job, !direct && worker.trim() === 'auto' ? agentId : worker)
    job.content = handoff(log.read().filter(l => l.ref !== ref && l.ref !== reference(u)), direct ? draft.note : '음성에서 온 요청, 잘못 들었을 수 있음.', draft.request)
    if (job.content.length > 1200) {
      work.fail(job, '요청이 너무 길어서 보내지 않았어.', 'refused')
      return say('요청이 너무 길어. 글로 남겨 줘.')
    }
    const insert = db.prepare(`INSERT INTO voice_requests(ref,owner,channel,agent,content,state) VALUES(?,?,?,?,?,'waiting')
      ON CONFLICT(ref) DO UPDATE SET agent=excluded.agent,content=excluded.content,state='waiting',decision=NULL
      WHERE state='unlisted' AND owner=excluded.owner AND channel=excluded.channel`)
    if (!insert.run(ref, ownerId, channelId, job.agent, job.content).changes) return
    Object.assign(job, { state: 'waiting', told: 'no' })
    plays.set(job, player.stream(generation, ownerId, { kind: 'reply', refs: [reference(u)] }, { group: 'work', endMs: u.endMs }))
    if (direct) return deliver(job)
    try {
      const d = await read<{ ok: boolean; request_id: string }>('/api/decisions', { agent_id: agentId, target: { channel_id: channelId },
        ref, record_only: true, title: job.to === self ? '이 음성 요청을 실행할까요?' : `이 음성 요청을 ${job.to}에게 맡길까요?`, context: job.content, options })
      if (!d.ok || !/^[a-f0-9-]{36}$/.test(d.request_id)) throw new Error('invalid decision')
      job.decision = d.request_id
      db.prepare('UPDATE voice_requests SET decision=? WHERE ref=?').run(job.decision, ref)
      if (!valid() || job.halted) return close(job)
      await approval(job)
    } catch (error) {
      if (!job.decision) {
        work.fail(job, '결정 글을 확인 못 해서 보내지 않았어.', 'expired')
        void respond(job, '결정 글을 확인 못 해서 요청을 보내지 않았어.')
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
    if (intent === 'stop') stops++
    if (intent === 'stop') return finish(work.cancel(result.foreground, job => close(job).catch(failed)))
    if (!resolved && intent === 'status') return converse(u, result, open, 'check')
    if (!resolved && intent === 'think') return converse(u, result, open, 'think')
    if (!resolved && result.route === 'conversation') return converse(u, result, open, uncertain && halted ? undefined : 'neutral')
    const owed = open && !open.uncertain ? work.begin({ asked: open.asked }) : undefined
    try {
      if (!resolved && intent === 'approval') await say(work.find('waiting') ? '승인이나 거절은 결정 글에서 골라 줘.' : '지금 기다리는 결정은 없어. 맡길 일이 있으면 무슨 일인지 말해 줘.', 'reply')
      else await entrust(u, result)
    } finally {
      if (owed && work.end(owed) && valid()) void converse(u, { ...result, intent: 'chat' }, owed, 'neutral', owed.asked).catch(failed)
    }
  }
  function context() {
    const speaking = player.playing(), lines = log.read()
    const last = lines.findLast(l => l.role === 'user' || l.kind === 'reply' || l.kind === 'result')
    const question = /[?？]\s*$/
    const asked = !!work.find('asking') || question.test(speaking) || (last?.role === 'assistant' && question.test(last.text))
    const waiting = work.find('waiting')
    const scene = { recent: recent(lines).map(said), opening: log.opening(), speaking: !!speaking, assistant_asked: asked, waiting_decision: !!waiting, agents: [...new Set(agents.flatMap(agent => [agent.name_ko, agent.name, agent.id]).filter(name => name != null))] }
    return { scene, key: JSON.stringify([scene, speaking, waiting?.ref]) }
  }
  let lastActive: string | undefined
  function observeWork() {
    let ready: (() => string | undefined) | undefined
    const pending = work.snapshot().then(read => ready = read, () => undefined)
    return { pending, current: () => ready }
  }
  async function decide(turn: Turn, signal: AbortSignal, observed?: ReturnType<typeof observeWork>) {
    const { scene, key } = context()
    if (!valid() || signal.aborted) return { key: '' }
    if (!scene.opening && murmur.test(turn.text) && !scene.assistant_asked && (scene.speaking || !scene.waiting_decision)) return { key }
    if (!scope.accepts(turn)) return { key, result: 'clarify' as const }
    const foreground = observed ?? observeWork()
    const result = await classify(scope, turn, io, scene, signal)
    return { key, result, foreground, ms: Date.now() - turn.endMs }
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
      if (guess.key !== context().key) guess = await decide(turn, signal, guess.foreground)
      if (!valid() || signal.aborted) return settle('stop')
      const ms = guess.ms ?? Date.now() - turn.endMs
      if (guess.key !== context().key) { log.classify(turn, ms, 4); settle(); return failed() }
      const result = guess.result
      if (!result || result === 'clarify' || result.intent === 'not_for_me')
        log.classify(turn, ms, !result ? 1 : result === 'clarify' ? 2 : 3)
      else log.classify(turn, ms, result.intent === 'stop_speaking' ? 5 : 0, result.uncertain ? 1 : 2)
      const read = guess.foreground?.current()
      const wait = result && result !== 'clarify' && (result.intent === 'stop' || result.intent === 'status')
      const observation = wait ? guess.foreground!.pending : Promise.resolve(read)
      const foreground = observation.then(get => {
        if (get && valid()) return lastActive = get()
        if (!wait) return lastActive
      })
      void accept(turn, result && result !== 'clarify'
        ? { ...result, foreground, unconfirmed: !wait && !read || undefined } : result, settle).catch(failed)
    },
  }, ports.prepared)

  async function poll() {
    if (polling || left || !joined) return
    if (!valid()) return leave()
    polling = true
    try {
      const waiting = work.busy() ? undefined : work.find('waiting')
      await Promise.all([work.poll(failed).catch(failed), waiting && approval(waiting).catch(failed)])
      const kept = work.busy() ? undefined : work.find('held')
      if (kept) await deliver(kept)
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
    const waiting = work.find('waiting')
    await Promise.all([waiting && close(waiting).catch(failed), Promise.race([sends, new Promise(done => setTimeout(done, 30_000).unref())])])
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
      say(notice, 'intro')
      void read<{ agents: Agent[] } | null>('/api/agents').then(list => { agents = list?.agents ?? [] }).catch(failed)
      timer = setInterval(poll, 3000).unref()
      const debts = db.prepare("SELECT ref FROM recent_voice_requests WHERE state='sending' AND owner=? AND channel=?")
      for (const { ref } of debts.all(ownerId, channelId))
        void send(unknown).then(() => db.prepare("UPDATE voice_requests SET state='unknown' WHERE ref=?").run(ref)).catch(failed)
      return
    }
    if (!valid()) return leave()
    if (event.type === 'participant') {
      if (!event.present && event.userId === ownerId) return leave()
      if (event.present) say(notice, 'arrival')
    }
    if (event.type !== 'speechStart') player.observe(event)
    await receiveAudio(event)
  }
  return { receive, poll, leave, heard: log.heard, farewell() {
    if (!joined || left || !binding.ownerVerified || !binding.externalConsent) return
    const pcm16 = savedClip(goodbye)?.pcm16
    if (pcm16) return { generation, userId: ownerId, pcm16 }
  } }
}
