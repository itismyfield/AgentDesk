import { randomBytes } from 'node:crypto'
import { answer } from './answer.ts'
import type { VoiceBudget } from './budget.ts'
import { classify, turnRequest, VoiceScope, type Classified, type Said } from './classify.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { listen, type Settle, type Turn } from './listen.ts'
import { modelConfig, type ModelConfig, type VoiceTransport } from './model_config.ts'
import { voicePlayer } from './player.ts'
import { results, snowflake, type Api, type Speech, type Target } from './results.ts'
import { voiceTransport } from './transport.ts'
import { synthesize, type SpokenClip, type Synthesis } from './tts.ts'

interface Binding extends Target {
  callId: string; generation: number; guildId: string; ownerId: string; ownerVerified: boolean; externalConsent: boolean
}
interface Ports {
  config?: ModelConfig; split?: boolean; budget: VoiceBudget; call: VoiceCall; api: Api; interaction: VoiceTransport['interaction']
  authorized(binding: Readonly<Binding>): boolean
  authority?(): AbortSignal
  failed(): void
  models?: Parameters<typeof listen>[2]
}
type Pending = { ref: string; content: string; id: string; announced: boolean }
type Instruction = Classified & { foreground?: string; authority?: AbortSignal }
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

export function voiceAuthority(verify: () => Promise<boolean>, unavailable: () => void, lost: () => void) {
  let controller = new AbortController(), checking: Promise<boolean> | undefined
  let outage: NodeJS.Timeout | undefined, closed = false
  const close = () => { closed = true; clearTimeout(outage); controller.abort() }
  const revoke = () => { close(); lost() }
  return {
    get signal() { return controller.signal }, close,
    check() {
      if (closed) return Promise.resolve(false)
      return checking ??= verify().then(ok => {
        if (closed) return false
        if (!ok) { revoke(); return false }
        clearTimeout(outage); outage = undefined
        if (controller.signal.aborted) controller = new AbortController()
        return true
      }, () => {
        if (closed) return false
        if (!controller.signal.aborted) { controller.abort(); unavailable() }
        outage ??= setTimeout(revoke, 120_000)
        return false
      }).finally(() => { checking = undefined })
    },
  }
}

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
  const available = () => valid() && !ports.authority?.().aborted
  const work = results(binding, read, say, () => !composing && player.idle())
  let pending: Pending | undefined, timer: NodeJS.Timeout | undefined
  let joined = false, left = false, polling = false
  let speech = Promise.resolve(), noticeAudio: Buffer | undefined
  let deciding: Promise<unknown> = speech
  const talk: Said[] = []
  let composing: { asked: Said[]; uncertain: Classified['uncertain']; cut(): void } | undefined
  const timed = db.prepare('INSERT OR IGNORE INTO voice_answers(ref,first_text_ms,first_clip_ms,requests,rejected,audio) VALUES(?,?,?,?,?,?)')
  function hear(text = '(말하다가 끊김)') {
    const last = talk.at(-1)
    if (last?.role === 'assistant') last.text += ' ' + text
    else talk.push({ role: 'assistant', text })
  }
  function request(path: string, body?: unknown, signal?: AbortSignal) {
    const signals = [AbortSignal.timeout(10_000)]
    if (!path.endsWith('/close')) {
      if (!available()) throw new Error('expired call')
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
  async function speak(text: string, fixed: boolean, play?: (clip: SpokenClip) => void): Promise<Synthesis> {
    const saved = fixed ? savedClip(text) : undefined
    if (saved) { play?.(saved); return { clip: saved } }
    const result = await synthesize(scope, speaker, config, text, io, undefined, play)
    if (fixed && 'clip' in result && available()) saveClip.run(text, clipSettings, result.clip.pcm16)
    return result
  }
  async function unheard(text: string, posted = false) {
    failed()
    const sent = posted || !!text && await send('notify', text).then(() => true, () => false)
    const play = player.stream(generation, ownerId), saved = savedClip(sent ? written : unanswered)
    if (saved && available()) play(saved)
    play.close()
    if (!text && available()) await send('notify', unanswered)
  }
  function say(text: string, kind: Speech = 'notice') {
    const play = player.stream(generation, ownerId, kind === 'reply' || kind === 'result' ? hear : undefined)
    speech = speech.then(async () => {
      if (!available() || play.signal.aborted) return play.cut()
      try {
        const result = await speak(text, kind !== 'result', clip => { if (available()) play(clip) })
        if ('clip' in result && available()) {
          if (text === notice) noticeAudio = result.clip.pcm16
        } else if ('error' in result && available() && !play.signal.aborted) await (kind === 'progress' ? failed() : unheard(text, kind === 'result'))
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
    if (!available()) return
    const claim = db.prepare(`UPDATE voice_requests SET state='sending' WHERE ref=? AND content=? AND
      decision IS ? AND state='waiting' AND owner=? AND channel=? AND agent=?`)
    if (!claim.run(p.ref, p.content, p.id || null, ownerId, channelId, agentId).changes) return
    try {
      const id = await send('command', p.content)
      db.prepare("UPDATE voice_requests SET state='sent', message=? WHERE ref=?").run(id, p.ref)
      work.track(id)
      if (!p.id) say('찾아볼게.')
    } catch { say(unknown); failed() }
  }
  async function close(p: Pending) {
    db.prepare("UPDATE voice_requests SET state='expired' WHERE ref=? AND state='waiting'").run(p.ref)
    if (p.id) await read('/api/decisions/' + p.id + '/close', { body: '통화 종료로 요청이 만료됐습니다.' })
  }
  async function approval(p: Pending) {
    if (!p.id) return
    const d = await read<Decision>('/api/decisions/' + p.id)
    if (!available() || p !== pending || d?.request_id !== p.id || d.ref !== p.ref || d.context !== p.content ||
        d.agent_id !== agentId || d.target_channel_id !== channelId || d.logical_channel_id !== (parentId ?? channelId) ||
        !d.ok || d.record_only !== true || d.multiple !== false || d.recipient != null || d.expires_at != null ||
        d.options?.length !== 2 || options.some((o, i) => d.options[i]?.label !== o.label)) return
    if (d.publication === 'post_failed') {
      pending = undefined
      await close(p)
      return say('확인 글을 못 올렸어.')
    }
    if (d.publication !== 'disabled') return
    if (d.lifecycle === 'closed') {
      pending = undefined
      if (d.closed_at === null && d.selected_option === 1 && d.selected_options?.length === 1 && d.selected_options[0] === 1)
        await deliver(p)
      else db.prepare("UPDATE voice_requests SET state='declined' WHERE ref=?").run(p.ref)
    } else if (!p.announced && d.lifecycle === 'open' && d.selected_option === null && snowflake(d.forum_thread_id)) {
      p.announced = true
      say('방금 말한 일은 네가 골라 줘야 시작해. 결정 글에서 승인하거나 거절해 줘.')
      await send('notify', '음성 요청 확인 https://discord.com/channels/' + guildId + '/' + d.forum_thread_id)
    }
  }
  async function converse(u: Turn, said: Said, uncertain: Classified['uncertain']) {
    const play = player.stream(generation, ownerId, hear)
    const asked = [...composing?.asked ?? [], said]
    uncertain ??= composing?.uncertain
    composing?.cut()
    const mine = composing = { asked, uncertain, cut: play.cut }
    try {
      const result = await answer(scope, { ...u, text: asked.map(x => x.text).join('\n') }, config, io, clip => {
        if (composing === mine) composing = undefined
        if (available()) play(clip)
      }, ports.split, play.signal, { conversation: talk.filter(x => !asked.includes(x)), waiting_decision: pending?.content, uncertain_intent: uncertain })
        .finally(() => { if (composing === mine) composing = undefined })
      timed.run(reference(u), result.firstTextMs ?? null, result.firstClipMs ?? null, result.requests, Number(result.audio === 'rate-limit'), result.audio)
      if (available() && !play.signal.aborted && result.audio !== 'ready') uncertain ? failed() : await unheard(result.completed ? result.text : '')
    } finally { play.close() }
  }
  async function accept(u: Turn, result: Instruction | 'clarify' | undefined, settle: Settle) {
    if (!valid()) return settle('stop')
    if (!available() || !result || (typeof result === 'object' && result.authority?.aborted)) return settle()
    if (result === 'clarify') { settle('backchannel'); return say('잘 못 들었어. 한 번만 다시 말해 줘.') }
    const { intent } = result
    if (intent === 'not_for_me') return settle()
    settle(intent === 'stop' || intent === 'stop_speaking' ? 'stop' : 'continued')
    const said: Said = { role: 'user', text: u.text }
    talk.push(said)
    if (intent === 'stop_speaking') return
    if (intent === 'stop' || intent === 'status') return work.control(intent === 'stop', result.foreground)
    if (result.route === 'conversation') return converse(u, said, result.uncertain)
    if (intent === 'approval') return say(pending ? '승인이나 거절은 결정 글에서 골라 줘.' : '지금 기다리는 결정은 없어. 맡길 일이 있으면 무슨 일인지 말해 줘.', 'reply')
    if (pending) return say('아직 고르지 않은 결정 글이 있어. 그것부터 골라 주고 새 일은 다시 말해 줘.', 'reply')
    const draft = turnRequest(scope, u, result)
    if (!draft) return
    const ref = reference(u)
    const direct = result.route === 'direct' && result.intent === 'research'
    const content = (direct ? draft.note : '음성에서 온 요청, 잘못 들었을 수 있음.') + '\n' + draft.request
    if (content.length > 1200) return say('요청이 너무 길어. 글로 남겨 줘.')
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
        say('결정 글을 확인 못 해서 요청을 보내지 않았어.')
      }
      throw error
    }
  }
  async function decide(turn: Turn, settle: Settle): Promise<Instruction | 'clarify' | undefined> {
    if (!available()) return
    const authority = ports.authority?.(), speaking = player.playing(), last = talk.at(-1)
    if (murmur.test(turn.text) && !/\?\s*$/.test(speaking || (last?.role === 'assistant' ? last.text : '')) && (speaking || !pending)) settle()
    if (turn.confidence !== null && turn.confidence < 0.9) return 'clarify'
    const active = work.watcher().catch(() => undefined)
    const result = await classify(scope, turn, io, { recent: talk.slice(-6), speaking: !!speaking, waiting_decision: !!pending })
    if (result) return { ...result, authority, ...(['stop', 'status'].includes(result.intent) ? { foreground: await active } : {}) }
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
      if (available()) log.run(reference(turn), turn.userId, turn.text, turn.confidence)
    },
    async classify(_, turn, settle) {
      const previous = deciding, result = decide(turn, settle)
      deciding = Promise.allSettled([previous, result]).then(() => {})
      await previous
      return result
    },
    accept(turn, result, settle) { void accept(turn, result, settle).catch(failed) },
  }, ports.models)

  async function poll() {
    if (polling || left || !joined) return
    if (!valid()) return leave()
    if (!available()) return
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
      void speech.then(async () => { for (const text of [written, unanswered]) if (available()) await speak(text, true) }).catch(failed)
      timer = setInterval(poll, 3000).unref()
      const debts = db.prepare("SELECT ref FROM recent_voice_requests WHERE state='sending' AND owner=? AND channel=?")
      for (const { ref } of debts.all(ownerId, channelId))
        void send('notify', unknown).then(() => db.prepare("UPDATE voice_requests SET state='unknown' WHERE ref=?").run(ref)).catch(failed)
      return
    }
    if (!valid()) return leave()
    if (event.type === 'participant') {
      if (!event.present && event.userId === ownerId) return leave()
      if (event.present && noticeAudio && available()) player.say({ text: notice, pcm16: noticeAudio }, generation, ownerId)
    }
    if (event.type !== 'speechStart') player.observe(event)
    if (available()) await receiveAudio(event)
  }
  return { receive, poll, leave, suspend: player.suspend }
}
