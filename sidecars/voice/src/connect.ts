import { randomBytes } from 'node:crypto'
import { answer } from './answer.ts'
import type { VoiceBudget } from './budget.ts'
import { classify, turnRequest, VoiceScope, type Classified } from './classify.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { listen, type Turn } from './listen.ts'
import { modelConfig, type ModelConfig, type VoiceTransport } from './model_config.ts'
import { voicePlayer } from './player.ts'
import { results, snowflake, type Api, type Target } from './results.ts'
import { voiceTransport } from './transport.ts'
import { synthesize, type SpokenClip, type Synthesis } from './tts.ts'

interface Binding extends Target {
  callId: string; generation: number; guildId: string; ownerId: string; ownerVerified: boolean; externalConsent: boolean
}
interface Ports {
  config?: ModelConfig; split?: boolean; budget: VoiceBudget; call: VoiceCall; api: Api; interaction: VoiceTransport['interaction']
  authorized(binding: Readonly<Binding>): boolean
  failed(): void
  models?: Parameters<typeof listen>[2]
}
type Pending = { ref: string; content: string; id: string; announced: boolean }
type Instruction = Classified & { foreground?: string }
type Decision = {
  ok: boolean; multiple: boolean; expires_at?: string
  request_id: string; ref: string; agent_id: string; target_channel_id: string; logical_channel_id: string
  record_only: boolean; recipient?: string; context: string; publication: string; forum_thread_id?: string
  lifecycle: string; closed_at: string | null; selected_option: number | null; selected_options: number[] | null
  options: { label: string }[]
}
const options = ['승인', '거절'].map(label => ({ label, recommendation_percent: 50 }))
const notice = '이 방에서 하는 말은 이 기기에 글로 기록하고 30일 동안 보관합니다. 주인의 요청만 외부 서비스로 보낼 수 있어요.'
const written = '지금은 소리로 읽을 수 없어서 글로 남겼어요.'
const unanswered = '지금은 답을 드리지 못했어요.'
const unknown = '음성 요청을 보냈는지 확인하지 못했어요. 글방을 확인해 주세요. 다시 보내지 않을게요.'

export function connectVoice(input: Binding, ports: Ports) {
  const binding = Object.freeze({ ...input })
  const { ownerId, generation, channelId, parentId, agentId, guildId, callId } = binding
  const { call, failed } = ports
  const { db } = ports.budget
  if (!callId || !agentId || ![ownerId, channelId, guildId, parentId ?? channelId].every(snowflake)) throw new Error('invalid voice binding')
  const scope = new VoiceScope(binding, ports.budget)
  const capability = randomBytes(32).toString('hex')
  let clip = 0
  const log = db.prepare('INSERT INTO voice_log(ref,speaker,transcript,confidence) VALUES(?,?,?,?)')
  const player = voicePlayer(call, () => undefined, 1500, text => {
    log.run(`voice-${callId}-${generation}-reply-${++clip}`, 'assistant', text, null)
  })
  const config = modelConfig(ports.config)
  const clipSettings = JSON.stringify([config.tts, config.voice])
  const readClip = db.prepare('SELECT pcm FROM voice_clips WHERE text=? AND settings=?')
  const saveClip = db.prepare('INSERT OR REPLACE INTO voice_clips(text,settings,pcm) VALUES(?,?,?)')
  const speaker = { userId: ownerId, generation, text: '안내', confidence: 1 }
  function valid() {
    return joined && !left && scope.accepts(speaker) && ports.authorized(binding) === true
  }
  const work = results(binding, read, say)
  let pending: Pending | undefined, timer: NodeJS.Timeout | undefined
  let joined = false, left = false, polling = false, clarifying = 0
  let speech = Promise.resolve(), noticeAudio: Buffer | undefined
  let conversation: AbortController | undefined
  function request(path: string, body?: unknown, signal?: AbortSignal) {
    const signals = [AbortSignal.timeout(10_000)]
    if (!path.endsWith('/close')) {
      if (!valid()) throw new Error('expired call')
      signals.push(scope.signal)
    }
    if (signal) signals.push(signal)
    const headers = new Headers({ 'content-type': 'application/json' })
    if (path.startsWith('/api/decisions')) headers.set('x-agentdesk-decision-owner', capability)
    return ports.api(path, { method: body ? 'POST' : 'GET', headers, body: JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.any(signals) })
  }
  async function read<T>(path: string, body?: object): Promise<T> {
    const response = await request(path, body)
    if (!response.ok) {
      if (!body && response.status === 404) return null as T
      throw new Error('voice API unavailable')
    }
    return JSON.parse(await response.text(), (key, value, context?: { source?: string }) =>
      typeof value === 'number' && key.endsWith('_id') ? context?.source : value)
  }
  const io: VoiceTransport = { interaction: ports.interaction, decision: voiceTransport(request).decision }
  function savedClip(text: string): SpokenClip | undefined {
    const pcm = readClip.get(text, clipSettings)?.pcm as Uint8Array | undefined
    return pcm && { text, pcm16: Buffer.from(pcm), stream: 'end' }
  }
  async function speak(text: string, fixed: boolean, canRetry: () => boolean, play?: (clip: SpokenClip) => void): Promise<Synthesis> {
    const saved = fixed ? savedClip(text) : undefined
    if (saved) { play?.(saved); return { clip: saved } }
    const result = await synthesize(scope, speaker, config, text, io, undefined, play, canRetry)
    if (fixed && 'clip' in result && valid()) saveClip.run(text, clipSettings, result.clip.pcm16)
    return result
  }
  async function unheard(text: string | undefined, play: (clip: SpokenClip) => void) {
    failed()
    const sent = !!text && await send('notify', text).then(() => true, () => false)
    if (valid()) await speak(sent ? written : unanswered, true, valid, play)
    if (!text && valid()) await send('notify', unanswered)
  }
  function say(text: string, fixed = true) {
    speech = speech.then(async () => {
      if (!valid()) return
      const play = player.stream(generation, ownerId)
      try {
        const result = await speak(text, fixed, () => valid() && play.current(), clip => { if (valid()) play(clip) })
        if ('clip' in result && valid()) {
          if (text === notice) noticeAudio = result.clip.pcm16
        } else if ('error' in result && valid() && play.current()) await unheard(text, play)
      } finally { if (valid()) play.close() }
    }).catch(failed)
  }
  async function send(bot: 'command' | 'notify', content: string) {
    const r = await read<{ ok: boolean; channel_id: string; message_id: string; bot: string }>(
      '/api/discord/send', { channel_id: channelId, content, bot })
    if (!r.ok || r.bot !== bot || r.channel_id !== channelId || !snowflake(r.message_id)) throw new Error('no receipt')
    return r.message_id
  }
  async function deliver(p: Pending) {
    if (!valid()) return
    const claim = db.prepare(`UPDATE voice_requests SET state='sending' WHERE ref=? AND content=? AND
      decision IS ? AND state='waiting' AND owner=? AND channel=? AND agent=?`)
    if (!claim.run(p.ref, p.content, p.id || null, ownerId, channelId, agentId).changes) return
    try {
      const id = await send('command', p.content)
      db.prepare("UPDATE voice_requests SET state='sent', message=? WHERE ref=?").run(id, p.ref)
      work.track(id)
      if (!p.id) say('찾아볼게요.')
    } catch { say(unknown); failed() }
  }
  async function close(p: Pending) {
    db.prepare("UPDATE voice_requests SET state='expired' WHERE ref=? AND state='waiting'").run(p.ref)
    if (p.id) await read('/api/decisions/' + p.id + '/close', { body: '통화 종료로 요청이 만료됐습니다.' })
  }
  async function approval(p: Pending) {
    if (!p.id) return
    const d = await read<Decision>('/api/decisions/' + p.id)
    if (!valid() || p !== pending || d?.request_id !== p.id || d.ref !== p.ref || d.context !== p.content ||
        d.agent_id !== agentId || d.target_channel_id !== channelId || d.logical_channel_id !== (parentId ?? channelId) ||
        !d.ok || d.record_only !== true || d.multiple !== false || d.recipient != null || d.expires_at != null ||
        d.options?.length !== 2 || options.some((o, i) => d.options[i]?.label !== o.label)) return
    if (d.publication === 'post_failed') {
      pending = undefined
      await close(p)
      return say('확인 글을 게시하지 못했어요.')
    }
    if (d.publication !== 'disabled') return
    if (d.lifecycle === 'closed') {
      pending = undefined
      if (d.closed_at === null && d.selected_option === 1 && d.selected_options?.length === 1 && d.selected_options[0] === 1)
        await deliver(p)
      else db.prepare("UPDATE voice_requests SET state='declined' WHERE ref=?").run(p.ref)
    } else if (!p.announced && d.lifecycle === 'open' && d.selected_option === null && snowflake(d.forum_thread_id)) {
      p.announced = true
      say('방금 요청을 실행할까요? 결정 글에서 승인하거나 거절해 주세요.')
      await send('notify', '음성 요청 확인 https://discord.com/channels/' + guildId + '/' + d.forum_thread_id)
    }
  }
  async function accept(u: Turn, result?: Instruction) {
    if (!valid() || !result || !scope.accepts(u)) return
    hush()
    if (result.intent === 'stop' || result.intent === 'status') return work.control(result.intent === 'stop', result.foreground)
    if (pending) return
    if (result.route === 'conversation') {
      const request = conversation = new AbortController()
      const play = player.stream(generation, ownerId)
      try {
        const result = await answer(scope, u, config, io, clip => { if (valid()) play(clip) },
          ports.split, request.signal, player.history(), valid)
        if (valid() && !request.signal.aborted && result.audio !== 'ready') await unheard(result.unspoken, play)
      } finally { if (valid()) play.close() }
      return
    }
    const draft = turnRequest(scope, u, result)
    if (!draft) return
    const ref = reference(u)
    const direct = result.route === 'direct' && result.intent === 'research'
    const content = (direct ? draft.note : '음성에서 온 요청, 잘못 들었을 수 있음.') + '\n' + draft.request
    if (content.length > 1200) return say('요청이 너무 길어요. 글로 남겨 주세요.')
    const p = { ref, content, id: '', announced: false }
    const insert = db.prepare("INSERT OR IGNORE INTO voice_requests(ref,owner,channel,agent,content,state) VALUES(?,?,?,?,?,'waiting')")
    if (!insert.run(ref, ownerId, channelId, agentId, content).changes) return
    if (direct) return deliver(p)
    pending = p
    try {
      const d = await read<{ ok: boolean; request_id: string }>('/api/decisions', { agent_id: agentId, target: { channel_id: channelId },
        ref, record_only: true, title: '이 음성 요청을 실행할까요?', context: content, options })
      if (!d.ok || !/^[a-f0-9-]{36}$/.test(d.request_id)) throw new Error('invalid decision')
      p.id = d.request_id
      db.prepare('UPDATE voice_requests SET decision=? WHERE ref=?').run(p.id, ref)
      if (!valid()) return close(p)
      await approval(p)
    } catch (error) {
      if (!p.id) {
        pending = undefined
        say('결정 글을 확인하지 못했어요. 요청을 보내지 않았어요.')
      }
      throw error
    }
  }
  function hush() {
    conversation?.abort()
    player.classified('stop', generation, ownerId)
  }
  function clarify() {
    if (!valid()) return
    say(clarifying++ ? '이번에도 확실하지 않아서 아무것도 하지 않았어요.' : '잘 못 들었어요. 한 번만 다시 말씀해 주세요.')
  }
  const reference = (turn: Turn) => `voice-${callId}-${generation}-${turn.utterance}`
  const receiveAudio = listen<Instruction | 'clarify' | undefined>(ownerId, {
    playing: player.playing, failed,
    speech(userId) {
      if (userId !== ownerId) return
      const id = player.observe({ type: 'speechStart', userId, generation })
      if (id === undefined) return
      return (text?: string) => {
        const resume = !text?.trim() || /^\s*(응|네|그래|음|어)[,.!\s]*$/.test(text)
        player.speechDecision(generation, userId, id, resume ? 'backchannel' : 'continued')
      }
    },
    record(turn) {
      log.run(reference(turn), turn.userId, turn.text, turn.confidence)
    },
    async classify(_, turn) {
      if (!valid() || /^\s*(응|네|그래|음|어|승인|좋아|해)[\s,.!]*(해|진행해|해줘)?[.!\s]*$/.test(turn.text)) return
      if (turn.confidence !== null && turn.confidence < 0.9) return 'clarify' as const
      const awaitingApproval = !!pending
      const active = work.watcher().catch(() => undefined)
      const result = await classify(scope, turn, io)
      if (result === 'clarify') return result
      if (result?.intent === 'stop' || result?.intent === 'status') return { ...result, foreground: await active }
      if (!awaitingApproval) return result
    },
    clarify,
    accept(turn, intent) {
      if (intent === 'clarify') { hush(); return clarify() }
      if (intent && valid()) clarifying = 0
      void accept(turn, intent).catch(failed)
    },
  }, ports.models)

  async function poll() {
    if (polling || left || !joined) return
    if (!valid()) return leave()
    polling = true
    try { await Promise.all([work.poll(failed).catch(failed), pending && approval(pending).catch(failed)]) }
    finally { polling = false }
  }
  async function leave() {
    if (left) return
    left = true
    clearInterval(timer)
    scope.leave()
    const event = { type: 'left', generation } as const
    player.observe(event)
    await receiveAudio(event)
    if (pending) await close(pending).catch(failed)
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
      say(notice)
      void speech.then(async () => { for (const text of [written, unanswered]) if (valid()) await speak(text, true, valid) }).catch(failed)
      timer = setInterval(poll, 3000).unref()
      const debts = db.prepare("SELECT ref FROM recent_voice_requests WHERE state='sending' AND owner=? AND channel=?")
      for (const { ref } of debts.all(ownerId, channelId))
        void send('notify', unknown).then(() => db.prepare("UPDATE voice_requests SET state='unknown' WHERE ref=?").run(ref)).catch(failed)
      return
    }
    if (!valid()) return leave()
    if (event.type === 'participant') {
      if (!event.present && event.userId === ownerId) return leave()
      if (event.present && noticeAudio) player.say({ text: notice, pcm16: noticeAudio }, generation, ownerId)
    }
    if (event.type !== 'speechStart') player.observe(event)
    await receiveAudio(event)
  }
  return { receive, poll, leave }
}
