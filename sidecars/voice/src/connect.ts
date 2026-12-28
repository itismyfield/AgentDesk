import { randomBytes } from 'node:crypto'
import { answer } from './answer.ts'
import type { VoiceBudget } from './budget.ts'
import { classify, turnRequest, VoiceScope, type Classified, type Said } from './classify.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { goodbye, phraseClips } from './fillers.ts'
import { listen, type Settle, type Turn } from './listen.ts'
import { modelConfig, ttsModels, type ModelConfig, type VoiceTransport } from './model_config.ts'
import { voicePlayer } from './player.ts'
import { results, snowflake, statusText, type Api, type Speech, type Target } from './results.ts'
import { voiceTransport } from './transport.ts'
import { synthesize, type SpokenClip, type Synthesis } from './tts.ts'

interface Binding extends Target {
  callId: string; generation: number; guildId: string; ownerId: string; ownerVerified: boolean; externalConsent: boolean
}
interface Ports {
  config?: ModelConfig; split?: boolean; lateMs?: number; budget: VoiceBudget; call: VoiceCall; api: Api; interaction: VoiceTransport['interaction']
  authorized(binding: Readonly<Binding>): boolean
  phrasesAuthorized?(): boolean
  failed(): void
  models?: Parameters<typeof listen>[2]
}
type Play = ReturnType<ReturnType<typeof voicePlayer>['stream']>
type Pending = { ref: string; content: string; id: string; announced: boolean; play?: Play }
type Instruction = Classified & { foreground: Promise<string | undefined> }
type Decision = {
  ok: boolean; multiple: boolean; expires_at?: string
  request_id: string; ref: string; agent_id: string; target_channel_id: string; logical_channel_id: string
  record_only: boolean; recipient?: string; context: string; publication: string; forum_thread_id?: string
  lifecycle: string; closed_at: string | null; selected_option: number | null; selected_options: number[] | null
  options: { label: string }[]
}
const options = ['승인', '거절'].map(label => ({ label, recommendation_percent: 50 }))
const notice = '이 방에서 하는 말은 이 기기에 글로 기록하고 30일 동안 보관해. 주인이 한 말과 내 대답은 외부 서비스로 보낼 수 있어.'
const written = '지금은 소리로 읽을 수 없어서 글로 남겼어.'
const unanswered = '지금은 답을 못 했어.'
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
  let clip = 0
  const log = db.prepare('INSERT INTO voice_log(ref,speaker,transcript,confidence) VALUES(?,?,?,?)')
  const config = modelConfig(ports.config), phrases = phraseClips(ports.budget, config)
  const cached = (text: string) => {
    if (!valid() || ports.phrasesAuthorized?.() === false) return
    try { return savedClip(text, true)?.pcm16 } catch { failed() }
  }
  const player = voicePlayer(call, cached, ports.lateMs, text => {
    log.run(`voice-${callId}-${generation}-reply-${++clip}`, 'assistant', text, null)
  })
  const clipSettings = (model?: string) => JSON.stringify([model, config.voice])
  const readClip = db.prepare('SELECT pcm, settings FROM voice_clips WHERE text=?')
  const saveClip = db.prepare('INSERT OR REPLACE INTO voice_clips(text,settings,pcm) VALUES(?,?,?)')
  const speaker = { userId: ownerId, generation, text: '안내', confidence: 1 }
  function valid() {
    return joined && !left && scope.accepts(speaker) && ports.authorized(binding) === true
  }
  const work = results(binding, read, say, () => !composing && player.idle())
  let pending: Pending | undefined, timer: NodeJS.Timeout | undefined
  let joined = false, left = false, polling = false
  let speech = Promise.resolve(), noticeAudio: Buffer | undefined
  const talk: Said[] = []
  let composing: { asked: Said[]; uncertain?: string; signal: AbortSignal; cut(): void } | undefined
  const timed = db.prepare('INSERT OR IGNORE INTO voice_answers(ref,first_text_ms,first_clip_ms,requests,rejected,audio) VALUES(?,?,?,?,?,?)')
  function hear(text = '(말하다가 끊김)') {
    const last = talk.at(-1)
    if (last?.role === 'assistant') last.text += ' ' + text
    else talk.push({ role: 'assistant', text })
  }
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
  function savedClip(text: string, prepared = false, replaying = false): SpokenClip | undefined {
    const exact = phrases.read(text)
    if (exact) return { text, pcm16: exact, stream: 'end' }
    if (prepared) return
    const saved = readClip.get(text), models = replaying || ports.budget.ttsModel(config.tts) !== config.tts ? ttsModels : [config.tts]
    if (saved && models.some(model => clipSettings(model) === saved.settings))
      return { text, pcm16: Buffer.from(saved.pcm as Uint8Array), stream: 'end' }
  }
  async function speak(text: string, fixed: boolean, play?: Play): Promise<Synthesis> {
    const saved = fixed ? savedClip(text) : undefined
    if (saved) { play?.(saved); return { clip: saved } }
    const result = await synthesize(scope, speaker, config, text, io, { signal: play?.signal, play(clip) { if (valid()) play?.(clip) } })
    if (fixed && 'clip' in result && valid()) saveClip.run(text, clipSettings(result.clip.model), result.clip.pcm16)
    return result
  }
  async function unheard(text: string, posted = false) {
    failed()
    const sent = posted || !!text && await send('notify', text).then(() => true, () => false)
    replay(sent ? written : unanswered)
    if (!text && valid()) await send('notify', unanswered)
  }
  function replay(text: string) {
    const play = player.stream(generation, ownerId), saved = savedClip(text, false, true)
    if (saved && valid()) play(saved)
    play.close()
  }
  function say(text: string, kind: Speech = 'notice', play = player.stream(generation, ownerId, kind === 'reply' || kind === 'result' ? hear : undefined)) {
    speech = speech.then(async () => {
      if (!valid() || play.signal.aborted) return
      try {
        const result = await speak(text, kind !== 'result', play)
        if ('clip' in result && valid()) {
          if (text === notice) noticeAudio = result.clip.pcm16
        } else if ('error' in result && valid() && !play.signal.aborted) {
          play.close()
          await (kind === 'progress' ? failed() : unheard(text, kind === 'result'))
        }
      } finally { if (valid()) play.close() }
    }).catch(failed)
    return speech
  }
  async function send(bot: 'command' | 'notify', content: string) {
    const r = await read<{ ok: boolean; channel_id: string; message_id: string; bot: string }>(
      '/api/discord/send', { channel_id: channelId, content, bot })
    if (!r.ok || r.bot !== bot || r.channel_id !== channelId || !snowflake(r.message_id)) throw new Error('no receipt')
    return r.message_id
  }
  function respond(p: Pending, text: string) {
    say(text, 'notice', p.play)
    p.play = undefined
  }
  async function deliver(p: Pending) {
    if (!valid()) return
    const claim = db.prepare(`UPDATE voice_requests SET state='sending' WHERE ref=? AND content=? AND
      decision IS ? AND state='waiting' AND owner=? AND channel=? AND agent=?`)
    if (!claim.run(p.ref, p.content, p.id || null, ownerId, channelId, agentId).changes) return p.play?.close()
    try {
      const id = await send('command', p.content)
      db.prepare("UPDATE voice_requests SET state='sent', message=? WHERE ref=?").run(id, p.ref)
      work.track(id, p.content.slice(p.content.indexOf('\n') + 1))
      if (!p.id) respond(p, '찾아볼게.')
    } catch { respond(p, unknown); failed() }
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
      return respond(p, '확인 글을 못 올렸어.')
    }
    if (d.publication !== 'disabled') return
    if (d.lifecycle === 'closed') {
      pending = undefined
      p.play?.close(); p.play = undefined
      if (d.closed_at === null && d.selected_option === 1 && d.selected_options?.length === 1 && d.selected_options[0] === 1)
        await deliver(p)
      else db.prepare("UPDATE voice_requests SET state='declined' WHERE ref=?").run(p.ref)
    } else if (!p.announced && d.lifecycle === 'open' && d.selected_option === null && snowflake(d.forum_thread_id)) {
      p.announced = true
      respond(p, '방금 말한 일은 네가 골라 줘야 시작해. 결정 글에서 승인하거나 거절해 줘.')
      await send('notify', '음성 요청 확인 https://discord.com/channels/' + guildId + '/' + d.forum_thread_id)
    }
  }
  async function converse(u: Turn, said: Said, instruction: Instruction, fill?: 'check' | 'think') {
    const hint = actions.find(x => x === instruction.uncertain)
    const open = composing?.signal.aborted ? undefined : composing
    const asked = [...open?.asked ?? [], said], uncertain = hint ?? open?.uncertain
    open?.cut()
    const play = player.stream(generation, ownerId, hear, fill)
    const mine = composing = { asked, uncertain, signal: play.signal, cut: play.cut }
    try {
      const tasks = work.tasks(await instruction.foreground)
      if (!valid() || play.signal.aborted) return
      const status = instruction.intent === 'status' && !open ? statusText(tasks) : undefined
      if (status && !tasks.some(task => task.name)) return await say(status, 'reply', play)
      const result = await answer(scope, { ...u, text: asked.map(x => x.text).join('\n') }, config, io, clip => {
        if (composing === mine) composing = undefined
        if (valid()) play(clip)
      }, ports.split, play.signal, { conversation: talk.filter(x => !asked.includes(x)), tasks,
        waiting_decision: pending?.content, uncertain_intent: uncertain })
      timed.run(reference(u), result.firstTextMs ?? null, result.firstClipMs ?? null, result.requests, result.rejected, result.audio)
      if (!valid() || play.signal.aborted || result.audio === 'ready') return
      if (status && result.firstClipMs === undefined) {
        if (!result.completed) { failed(); return await say(status, 'reply', play) }
        const saved = savedClip(status)
        if (saved) {
          failed()
          play(saved)
          return send('notify', result.text)
        }
      }
      play.close()
      if (!uncertain) return unheard(result.completed ? result.text : '')
      failed()
      replay(unanswered)
    } finally {
      if (composing === mine) composing = undefined
      play.close()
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
    settle(intent === 'stop' || intent === 'stop_speaking' || (uncertain && halted) ? 'stop' : 'continued')
    const said: Said = { role: 'user', text: u.text }
    talk.push(said)
    if (intent === 'stop_speaking') return
    if (intent === 'stop') return work.cancel(await result.foreground)
    if (intent === 'status') return converse(u, said, result, 'check')
    if (result.route === 'conversation') return converse(u, said, result, uncertain && halted ? undefined : 'think')
    if (intent === 'approval') return say(pending ? '승인이나 거절은 결정 글에서 골라 줘.' : '지금 기다리는 결정은 없어. 맡길 일이 있으면 무슨 일인지 말해 줘.', 'reply')
    if (pending) return say('아직 고르지 않은 결정 글이 있어. 그것부터 골라 주고 새 일은 다시 말해 줘.', 'reply')
    const draft = turnRequest(scope, u, result)
    if (!draft) return
    const ref = reference(u)
    const direct = result.route === 'direct' && result.intent === 'research'
    const content = (direct ? draft.note : '음성에서 온 요청, 잘못 들었을 수 있음.') + '\n' + draft.request
    if (content.length > 1200) return say('요청이 너무 길어. 글로 남겨 줘.')
    const p: Pending = { ref, content, id: '', announced: false }
    const insert = db.prepare("INSERT OR IGNORE INTO voice_requests(ref,owner,channel,agent,content,state) VALUES(?,?,?,?,?,'waiting')")
    if (!insert.run(ref, ownerId, channelId, agentId, content).changes) return
    p.play = player.stream(generation, ownerId, undefined, 'work')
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
        respond(p, '결정 글을 확인 못 해서 요청을 보내지 않았어.')
      }
      throw error
    }
  }
  const allowed = () => valid() && ports.phrasesAuthorized?.() !== false
  function context() {
    const speaking = player.playing(), last = talk.at(-1)
    const asked = /[?？]\s*$/.test(speaking) || (last?.role === 'assistant' && /[?？]\s*$/.test(last.text))
    const scene = { recent: talk.slice(-6), speaking: !!speaking, assistant_asked: asked, waiting_decision: !!pending }
    return { scene, key: JSON.stringify([scene, speaking, pending?.ref, pending?.id]) }
  }
  async function decide(turn: Turn, signal: AbortSignal, observed?: ReturnType<typeof work.snapshot>) {
    const { scene, key } = context()
    if (!allowed() || signal.aborted) return { key: '' }
    if (murmur.test(turn.text) && !scene.assistant_asked && (scene.speaking || !pending)) return { key }
    if (turn.confidence !== null && turn.confidence < 0.9) return { key, result: 'clarify' as const }
    const foreground = observed ?? work.snapshot().catch(() => () => undefined)
    const result = await classify(scope, turn, io, scene, signal)
    return { key, result, foreground }
  }
  const reference = (turn: Turn) => `voice-${callId}-${generation}-${turn.utterance}`
  const receiveAudio = listen(ownerId, {
    playing: player.playing, failed,
    speech(userId) {
      if (userId !== ownerId) return
      const id = player.observe({ type: 'speechStart', userId, generation })
      if (id !== undefined) return (decision = 'backchannel') => player.speechDecision(generation, id, decision)
    },
    record(turn) {
      log.run(reference(turn), turn.userId, turn.text, turn.confidence)
    },
    classify: (_, turn, signal) => decide(turn, signal),
    async accept(turn, guess, settle, signal) {
      if (!allowed() || signal.aborted) return settle('stop')
      if (guess.key !== context().key) guess = await decide(turn, signal, guess.foreground)
      if (!allowed() || signal.aborted) return settle('stop')
      if (guess.key !== context().key) { settle(); return failed() }
      const result = guess.result
      const foreground = guess.foreground?.then(observe => allowed() ? observe() : undefined)
      void accept(turn, result && result !== 'clarify'
        ? { ...result, foreground: foreground ?? Promise.resolve(undefined) } : result, settle).catch(failed)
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
    const listening = receiveAudio(event)
    player.observe(event)
    await listening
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
      void speech.then(async () => { for (const text of [written, unanswered]) if (valid()) await speak(text, true) }).catch(failed)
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
  return { receive, poll, leave, farewell() {
    if (!joined || left || !binding.ownerVerified || !binding.externalConsent) return
    const pcm16 = savedClip(goodbye, true)?.pcm16
    if (pcm16) return { generation, userId: ownerId, pcm16 }
  } }
}
