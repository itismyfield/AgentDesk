import { randomBytes } from 'node:crypto'
import type { VoiceStore } from './store.ts'
import { answer } from './answer.ts'
import type { VoiceBudget } from './budget.ts'
import { classify, turnRequest, VoiceScope, type Classified } from './classify.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { listen, type Turn } from './listen.ts'
import { modelConfig, type VoiceTransport } from './model_config.ts'
import { voicePlayer } from './player.ts'
import { results, snowflake, type Api, type Target } from './results.ts'
import { synthesize } from './tts.ts'

interface Binding extends Target {
  callId: string; generation: number; guildId: string; ownerId: string; ownerVerified: boolean; externalConsent: boolean
}
interface Ports {
  store: VoiceStore; budget: VoiceBudget; call: VoiceCall; api: Api; interaction: VoiceTransport['interaction']
  authorized(binding: Readonly<Binding>): boolean
  failed(): void
  farewellPcm16?: Buffer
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
const unknown = '음성 요청을 보냈는지 확인하지 못했어요. 글방을 확인해 주세요. 다시 보내지 않을게요.'

export function connectVoice(input: Binding, ports: Ports) {
  const binding = Object.freeze({ ...input })
  const { ownerId, generation, channelId, parentId, agentId, guildId, callId } = binding
  const { store, call, failed } = ports
  const db = store.db
  if (ports.budget.store !== store || !store.available()) throw new Error('voice ledger mismatch')
  if (!callId || !agentId || ![ownerId, channelId, guildId, parentId ?? channelId].every(snowflake)) throw new Error('invalid voice binding')
  const scope = new VoiceScope(binding, ports.budget)
  const capability = randomBytes(32).toString('hex')
  const player = voicePlayer(call, () => undefined)
  const config = modelConfig()
  const speaker = { userId: ownerId, generation, text: '안내', confidence: 1 }
  function valid() {
    return joined && !left && scope.accepts(speaker) && ports.authorized(binding) === true
  }
  const work = results(binding, read, say)
  let pending: Pending | undefined, timer: NodeJS.Timeout | undefined, ending: NodeJS.Timeout | undefined
  let joined = false, left = false, polling = false, clarifying = false
  let speech = Promise.resolve(), noticeAudio: Buffer | undefined
  let conversation: AbortController | undefined
  async function read<T>(path: string, body?: object, signal?: AbortSignal): Promise<T> {
    if (!path.endsWith('/close') && !valid()) throw new Error('expired call')
    const headers = new Headers({ 'content-type': 'application/json' })
    if (path.startsWith('/api/decisions')) headers.set('x-agentdesk-decision-owner', capability)
    const response = await ports.api(path, { method: body ? 'POST' : 'GET', headers, body: JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.any([AbortSignal.timeout(10_000), ...(signal ? [signal] : [])]) })
    if (!response.ok) {
      if (!body && response.status === 404) return null as T
      throw Object.assign(new Error('voice API unavailable'), { status: response.status })
    }
    return JSON.parse(await response.text(), (key, value, context?: { source?: string }) =>
      typeof value === 'number' && key.endsWith('_id') ? context?.source : value)
  }
  const io: VoiceTransport = {
    interaction: ports.interaction,
    async decision(path, body, signal) {
      signal.throwIfAborted()
      try { return { status: 200, body: await read(path, body as object, signal) } }
      catch (error) { return { status: (error as { status?: number })?.status ?? 502, body: null } }
    },
  }
  function say(text: string) {
    speech = speech.then(async () => {
      if (!valid()) return
      const result = await synthesize(scope, speaker, config, text, io)
      if ('clip' in result && valid()) {
        if (text === notice) noticeAudio = result.clip.pcm16
        player.say(result.clip, generation, ownerId)
      } else if (valid()) failed()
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
  async function accept(turn: Turn, result?: Instruction) {
    if (!valid() || !result) return
    const u = { ...turn, confidence: turn.confidence ?? 0 }
    if (!scope.accepts(u)) return
    conversation?.abort()
    player.classified('stop', generation, ownerId)
    clarifying = false
    if (result.intent === 'stop' || result.intent === 'status') return work.control(result.intent === 'stop', result.foreground)
    if (pending) return
    if (result.route === 'conversation') {
      conversation = new AbortController()
      await answer(scope, u, config, io, clip => { if (valid()) player.say(clip, generation, ownerId) },
        true, conversation.signal, player.history())
      return
    }
    const draft = turnRequest(scope, u, result)
    if (!draft) return
    const ref = reference(turn)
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
  function clarify() {
    if (!clarifying && valid()) say('잘 못 들었어요. 한 번만 다시 말씀해 주세요.')
    clarifying = true
  }
  const reference = (turn: Turn) => `voice-${callId}-${generation}-${turn.utterance}`
  const receiveAudio = listen<Instruction | 'clarify' | undefined>(ownerId, {
    playing: player.playing, speech() {}, failed,
    record(turn) {
      if (!left && joined && ports.authorized(binding) === true) store.record(reference(turn),turn.userId,turn.text,turn.confidence)
    },
    async classify(_, turn) {
      if (!valid() || /^\s*(응|네|그래|승인|좋아|해)[\s,.!]*(해|진행해|해줘)?[.!\s]*$/.test(turn.text)) return
      if ((turn.confidence ?? 0) < 0.9) return 'clarify' as const
      const awaitingApproval = !!pending
      const active = work.watcher().catch(() => undefined)
      const result = await classify(scope, { ...turn, confidence: turn.confidence! }, io)
      if (result?.intent === 'stop' || result?.intent === 'status') return { ...result, foreground: await active }
      if (!awaitingApproval) return result
    },
    clarify,
    accept(turn, intent) {
      if (intent === 'clarify') return clarify()
      void accept(turn, intent).catch(failed)
    },
  }, ports.models)

  async function poll() {
    if (polling || left || !joined) return
    if (!valid()) return leave(!ports.budget.remaining() && ports.authorized(binding) === true)
    polling = true
    try { await Promise.all([work.poll(failed).catch(failed), pending && approval(pending).catch(failed)]) }
    finally { polling = false }
  }
  async function leave(budgetEnded = false) {
    if (left) return
    left = true
    clearInterval(timer)
    scope.leave()
    conversation?.abort()
    const event = { type: 'left', generation } as const
    player.observe(event)
    call.stopPlayback()
    const farewell = ports.farewellPcm16
    let playing = false
    try { playing = !!(budgetEnded && farewell?.length && farewell.length <= 160000 && farewell.length % 2 === 0
      && call.play({ generation,userId:ownerId,pcm16:farewell })) } catch { failed() }
    if (playing && farewell) ending = setTimeout(() => { ending = undefined; call.leave() },farewell.length / 32 + 120)
    else call.leave()
    await receiveAudio(event)
    if (pending) await close(pending).catch(failed)
  }
  async function receive(event: VoiceEvent) {
    if (event.generation !== generation) return
    if (left) {
      if (ending && (event.type === 'left' || event.type === 'reconnecting' ||
        (event.type === 'participant' && !event.present && event.userId === ownerId))) { clearTimeout(ending); ending = undefined; call.leave() }
      return
    }
    if (!joined && event.type !== 'joined') return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) return leave()
    if (event.type === 'joined' && !joined) {
      joined = true
      if (!valid()) return leave()
      say(notice)
      timer = setInterval(poll, 3000).unref()
      const debts = db.prepare("SELECT ref FROM voice_requests WHERE state='sending' AND owner=? AND channel=? AND created>unixepoch()-2592000")
      for (const { ref } of debts.all(ownerId, channelId))
        void send('notify', unknown).then(() => db.prepare("UPDATE voice_requests SET state='unknown' WHERE ref=?").run(ref)).catch(failed)
    }
    if (!valid()) return leave(!ports.budget.remaining() && ports.authorized(binding) === true)
    if (event.type === 'participant') {
      if (!event.present && event.userId === ownerId) return leave()
      if (event.present && noticeAudio) player.say({ text: notice, pcm16: noticeAudio }, generation, ownerId)
    }
    if (event.type !== 'speechStart') player.observe(event)
    await receiveAudio(event)
  }
  return { receive, poll, leave }
}
