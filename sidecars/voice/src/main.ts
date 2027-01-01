import { spawnSync } from 'node:child_process'
import { hostname } from 'node:os'
import timers from 'node:timers/promises'
import { defaults, openVoiceDb, prune, VoiceBudget } from './budget.ts'
import { roomChat } from './chat.ts'
import { connectVoice } from './connect.ts'
import { goodbye, phraseClips, preparePhrases } from './fillers.ts'
import { localModels, localTranscribe, ModelUnavailable, prepareModels } from './listen.ts'
import type { DaveState, VoiceCall, VoiceEvent, VoiceFrame } from './events.ts'
import { discord, startVoice } from './gateway.ts'
import { modelConfig, price } from './model_config.ts'
import { answerLatency } from './record.ts'
import { leftover, pendingRequests, snowflake, type Api, type Job } from './results.ts'
import { voiceTransport } from './transport.ts'
import { googleSpeech } from './tts.ts'
import type { PlayedClip } from './player.ts'

const lingerMs = 2 * 3_600_000

export function approved(env: NodeJS.ProcessEnv) {
  if (env.VOICE_ENABLED !== '1' || env.VOICE_EXTERNAL !== '1') return
  const config = modelConfig(JSON.parse(env.VOICE_MODELS ?? '{}'))
  for (const name of [config.model, 'gemini-decision-2'] as const) price(name)
  const experiment = env.VOICE_MODE === 'experiment'
  if (experiment ? env.VOICE_EXPERIMENT_APPROVED !== '1' || !env.VOICE_PREVIOUS_MICROS?.trim() : env.VOICE_MODE !== 'normal')
    throw new Error('voice mode and cost approval required')
  const budget = {
    monthlyMicros: Number(env.VOICE_MONTHLY_MICROS ?? defaults.monthlyMicros),
    callMs: env.VOICE_CALL_MINUTES === undefined ? defaults.callMs : Number(env.VOICE_CALL_MINUTES) * 60_000,
    experiment: experiment ? { approved: true as const, previousMicros: Number(env.VOICE_PREVIOUS_MICROS) } : undefined,
  }
  return { config, budget }
}

export function gemini(http: Api, key: string) {
  return voiceTransport((path, body, signal) => http('https://generativelanguage.googleapis.com' + path, {
    method: 'POST', redirect: 'error', signal, body: JSON.stringify(body),
    headers: { 'content-type': 'application/json', 'x-goog-api-key': key, 'Api-Revision': '2026-05-20' },
  }))
}

export async function prepareVoicePhrases(env: NodeJS.ProcessEnv, stateDir = discord.stateDir, speech = googleSpeech, open = localTranscribe) {
  const settings = approved(env)
  if (!settings || env.VOICE_HOST !== hostname() || !env.GOOGLE_TTS_KEY) throw new Error('voice preparation not approved')
  using db = openVoiceDb(stateDir, true)
  const budget = new VoiceBudget(db, settings.budget)
  let asr: ReturnType<typeof localTranscribe> | undefined
  try {
    return await preparePhrases(budget, { speech: speech(env.GOOGLE_TTS_KEY) }, pcm => asr!.run(pcm), () => {
      asr = open()
      return asr.run(Buffer.alloc(32000))
    })
  } finally { asr?.close() }
}

function sourceRevision() {
  function git(...args: string[]) {
    const result = spawnSync('git', ['--no-optional-locks', ...args], {
      cwd: import.meta.dirname, env: { PATH: process.env.PATH, HOME: process.env.HOME }, encoding: 'utf8', timeout: 2000,
    })
    return !result.error && result.status === 0 ? result.stdout : undefined
  }
  const commit = git('rev-parse', 'HEAD', 'HEAD:./main.ts')?.split('\n')[0]
  const revision = commit && /^[0-9a-f]{40}$/.test(commit) ? commit : null
  const changes = revision ? git('status', '--porcelain', '--untracked-files=no', '--', '..') : undefined
  return { revision, dirty: changes === undefined ? null : changes !== '' }
}

export async function startAssistant(env: NodeJS.ProcessEnv, gateway = discord, http: Api = fetch, models = localModels, speech = googleSpeech) {
  const settings = approved(env)
  if (!settings) return
  const connection = { ...sourceRevision(), joins: [] as { generation: number; dave: DaveState | null }[], reconnects: 0 }
  const { config } = settings
  const lateMs = Number(env.VOICE_LATE_MS ?? 4000)
  if (!/^\d+$/.test(env.VOICE_LATE_MS ?? '4000') || !Number.isSafeInteger(lateMs) || lateMs > 2_147_483_647) throw new Error('invalid voice delay')
  const { VOICE_GUILD_ID: guildId, VOICE_OWNER_ID: ownerId, VOICE_TEXT_CHANNEL_ID: channelId,
    VOICE_AGENT_ID: agentId, VOICE_API_ORIGIN: origin, VOICE_API_TOKEN: token, GEMINI_API_KEY: key, GOOGLE_TTS_KEY: speechKey } = env
  if (env.VOICE_HOST !== hostname() || !env.DISCORD_BOT_TOKEN || !token || !key || !speechKey || !agentId ||
      !snowflake(guildId) || !snowflake(ownerId) || !snowflake(channelId) || !snowflake(env.VOICE_CHANNEL_ID) ||
      !origin || new URL(origin).origin !== origin || !/^(https:\/\/|http:\/\/127\.0\.0\.1:)/.test(origin))
    throw new Error('invalid voice settings')
  const api: Api = async (path, init) => {
    const headers = new Headers(init.headers)
    headers.set('authorization', 'Bearer ' + token)
    const response = await http(origin + path, { ...init, headers, redirect: 'error', signal: init.signal ?? AbortSignal.timeout(10_000) })
    if (response.status === 401 || response.status === 403 && !path.endsWith('/handoff')) deny()
    return response
  }
  async function get<T>(path: string, _body?: object, stopping?: AbortSignal) {
    if (denied) throw new Error('voice authority lost')
    const response = await api(path, stopping ? { signal: AbortSignal.any([stopping, AbortSignal.timeout(10_000)]) } : {})
    if (!response.ok) throw new Error('voice target unavailable')
    return await response.json() as T
  }
  const db = openVoiceDb(gateway.stateDir, true)
  const room = env.VOICE_CHANNEL_ID
  const chat = roomChat(db, http, env.DISCORD_BOT_TOKEN, failed)
  let record: ReturnType<typeof chat.open> | undefined, prepared: ReturnType<typeof prepareModels> | undefined
  let call: VoiceCall | undefined, session: ReturnType<typeof connectVoice> | undefined
  let timer: NodeJS.Timeout | undefined, hourly: NodeJS.Timeout | undefined, refresh: NodeJS.Timeout | undefined
  let stopped = false, departed = false, limitReached = false, failures = 0, outage: number | undefined, closing = Promise.resolve()
  let checking = 0, denied = false, watching: Promise<number> | undefined
  const clips: PlayedClip[] = []
  const jobs: Job[] = []
  const recovery = { owner: ownerId, channel: channelId }
  let authorizeRecovery: (room?: string) => Promise<void>
  const hush = new AbortController()
  let cleaning = Promise.resolve()
  let farewell: { generation: number; bytes: number; accepted: number; resolve(): void } | undefined
  const done = Promise.withResolvers<void>()
  function failed() { failures++ }
  function detach(limit = false) {
    const previous = session
    session = undefined
    if (previous) closing = Promise.all([closing, previous.leave(limit)]).then(() => {}, failed)
  }
  async function linger() {
    const { signal } = hush
    for (const until = Date.now() + lingerMs; !denied && !signal.aborted && Date.now() < until;) {
      try {
        await authorizeRecovery()
        using late = openVoiceDb(gateway.stateDir)
        const { card } = roomChat(late, http, env.DISCORD_BOT_TOKEN!, failed, signal)
        if (!await leftover(late, path => get(path, undefined, signal), 'none', agentId!, async (room, ...args) => {
          await authorizeRecovery(room)
          signal.throwIfAborted()
          return card(room, ...args)
        }, recovery)) return
      } catch { failed() }
      await timers.setTimeout(15_000, undefined, { signal }).catch(() => {})
    }
  }
  async function stop(limit = false) {
    if (stopped) {
      if (!limit) farewell?.resolve()
      return done.promise
    }
    stopped = true
    limitReached = limit
    clearTimeout(timer)
    clearInterval(hourly)
    clearInterval(refresh)
    const announce = limit ? session : undefined
    let frame: VoiceFrame | undefined
    try { if (announce && !denied && outage === undefined && !checking) frame = session?.farewell() } catch { failed() }
    detach(limit)
    if (frame && call) {
      const ended = Promise.withResolvers<void>()
      farewell = { generation: frame.generation, bytes: frame.pcm16.length, accepted: 0, resolve: ended.resolve }
      const cap = setTimeout(ended.resolve, 5000)
      try {
        if (call.play(frame)) await ended.promise
        if (farewell.accepted === farewell.bytes) announce?.heard(goodbye, 'notice')
      } catch { failed() }
      finally { clearTimeout(cap); farewell = undefined }
    }
    try { call?.leave() } catch { failed() }
    if (announce && !denied && outage === undefined && !checking) {
      const body = JSON.stringify({ bot: 'notify', channel_id: channelId, content: goodbye })
      await api('/api/discord/send', { method: 'POST', headers: { 'content-type': 'application/json' }, body })
        .then(r => { if (!r.ok) failed() }, failed)
    }
    await closing
    prepared?.local.close()
    await Promise.all([cleaning, watching, record?.finish()]).catch(failed)
    done.resolve()
  }
  function fatal() { failed(); void stop() }
  function deny(): never {
    denied = true
    chat.abort()
    if (call) fatal()
    throw new Error('voice authority lost')
  }
  try {
    const budget = new VoiceBudget(db, {
      onLimit: () => void stop(true),
      waitForJoin: true,
      ...settings.budget,
    })
    const channel = await get<{ id: string; guild_id: string; parent_id?: string; type: number }>('/api/discord/channels/' + channelId)
    const thread = [10, 11, 12].includes(channel.type)
    const parentId = thread ? channel.parent_id : undefined
    if (channel.id !== channelId || channel.guild_id !== guildId || (thread ? !snowflake(parentId) : ![0, 5].includes(channel.type)))
      throw new Error('invalid voice target')
    async function verify(targetRoom = room) {
      await Promise.all([
        get<{ users: { role: string; discord_user_id: string }[] }>('/api/users').then(({ users }) => {
          if (!users.some(u => u.role === 'owner' && u.discord_user_id === ownerId)) deny()
        }),
        get<{ bindings: { agentId: string; channelId: string }[] }>('/api/discord/bindings').then(({ bindings }) => {
          if (bindings.some(b => Object.entries(b).some(([key, id]) => /channel/i.test(key) && id === room))) deny()
          if (targetRoom !== room && bindings.some(b => Object.entries(b).some(([key, id]) => /channel/i.test(key) && id === targetRoom))) throw new Error('original voice room unavailable')
          const matches = bindings.filter(b => b.channelId === (parentId ?? channelId))
          if (matches.length !== 1 || matches[0].agentId !== agentId) deny()
        }),
      ])
      outage = undefined
    }
    async function confirm() {
      checking++
      try { await verify() } catch (error) {
        if (Date.now() - (outage ??= Date.now()) >= 120_000) fatal()
        throw error
      } finally { checking-- }
    }
    await verify()
    authorizeRecovery = verify
    const checked: Api = async (path, init, before) => {
      if (init.method === 'POST' && path !== '/api/decision') {
        await confirm()
        init.signal?.throwIfAborted()
      }
      before?.()
      if (path.endsWith('/handoff') && typeof init.body === 'string') {
        const body = JSON.parse(init.body)
        if (body.delegation && body.origin_id) {
          db.prepare('UPDATE voice_requests SET server_card=1 WHERE ref=?').run(body.origin_id)
          const response = await api(path, { ...init, body: JSON.stringify({ ...body, voice_room_id: room }) })
          let localCard = response.status >= 400 && response.status < 500 && response.status !== 408
          if (response.ok) {
            const receipt = await response.clone().json() as { ok?: boolean; origin_id?: string; voice_room_id?: string; accept_card?: { error?: string } }
            if (receipt.accept_card?.error) failed()
            localCard = receipt.ok === false || (receipt.origin_id === body.origin_id && receipt.voice_room_id === undefined)
          }
          if (localCard) db.prepare('UPDATE voice_requests SET server_card=0 WHERE ref=?').run(body.origin_id)
          return response
        }
      }
      return api(path, init)
    }
    console.error('준비 안 된 문구 ' + phraseClips(budget).missing().length + '개.')
    prepared = prepareModels(models())
    await prepared.ready
    await chat.prune()
    const { interaction } = gemini(http, key), speak = speech(speechKey)
    const binding = { guildId, roomId: room, channelId, parentId, ownerId, agentId, ownerVerified: true, externalConsent: true, callId: budget.callId }
    function receive(event: VoiceEvent) {
      if (event.type === 'sent') {
        const join = connection.joins[event.generation - 1]
        if (join) join.dave = event.dave
      }
      if (stopped) {
        if (farewell?.generation === event.generation) {
          if (event.type === 'playbackProgress' && event.userId === ownerId) farewell.accepted = event.acceptedBytes
          const lost = event.type === 'error' && event.fatal || event.type === 'participant' && event.userId === ownerId && !event.present
          if (lost || event.type === 'left' || event.type === 'reconnecting' || (event.type === 'playbackStopped' && event.userId === ownerId)) farewell.resolve()
        }
        return
      }
      if (event.type === 'error' && event.fatal) return fatal()
      if (event.type === 'error' && event.stage === 'send') failed()
      if (event.type === 'participant' && event.userId === ownerId && !event.present) { departed = true; return void stop() }
      if (event.type === 'left') return detach()
      if (event.type === 'reconnecting') connection.reconnects++
      if (event.type === 'joined') {
        connection.joins.push({ generation: event.generation, dave: null })
        if (event.generation === 1) {
          budget.start()
          timer = setTimeout(() => void stop(true), budget.remaining())
        }
        session = connectVoice({ ...binding, generation: event.generation }, {
          budget, call: call!, config, split: env.VOICE_SPLIT !== '0', lateMs, api: checked, interaction, speech: speak, jobs,
          prepared: prepared!, failed, authorized: () => !stopped, changed: record!.changed, clip: entry => clips.push(entry),
        })
      }
      void session?.receive(event).catch(fatal)
    }
    call = startVoice(env, receive, gateway, db, async (bot, name) => {
      clearTimeout(timer)
      await confirm()
      if (stopped) return
      record = chat.open(budget.callId, room, bot, { id: ownerId, name }, deny)
      await record.flush()
    })
    if (!call) throw new Error('voice gateway unavailable')
    console.error('준비됨')
    timer = setTimeout(() => void stop(), 15 * 60_000)
    hourly = setInterval(() => { try { prune(db); cleaning = cleaning.then(chat.prune).catch(failed) } catch { fatal() } }, 3_600_000)
    refresh = setInterval(() => {
      void confirm().then(() => {
        if (stopped || watching) return
        watching = leftover(db, get, `voice-${budget.callId}-`, agentId, async (room, ...args) => {
          await authorizeRecovery(room)
          if (denied || stopped) throw new Error('voice authority lost')
          return chat.card(room, ...args)
        }, recovery).catch(() => (failed(), 0)).finally(() => { watching = undefined })
      }).catch(failed)
    }, 10_000)
    let owed = false
    const finished = done.promise.then(() => {
      try {
        const timing = db.prepare(`SELECT end_ms,asr_ms,classified_ms,text_ms,sound_ms,reason,audio FROM voice_answers
          JOIN voice_log USING(ref) WHERE call=? ORDER BY voice_log.rowid`).all(budget.callId)
        const pauses = db.prepare('SELECT start_ms,stop_ms,reason,paused_ms,resumed_ms FROM voice_pauses WHERE call=? ORDER BY rowid').all(budget.callId)
        owed = departed && !denied && pendingRequests(db, 'none', recovery).length > 0
        return { failures, limitReached, connection, totals: budget.totals(), usage: budget.usage(), timing, pauses, clips, latency: answerLatency(timing), missingTaskNames: jobs.filter(job => job.nameMissing).length }
      } finally { db.close() }
    })
    void finished.then(async () => {
      if (!owed || hush.signal.aborted) return
      console.error('끝나지 않은 일의 결과를 최대 두 시간 기다려 음성방 채팅에 남깁니다. 지금 끝내려면 Ctrl+C를 누르세요.')
      await linger()
    }).catch(() => {})
    return { stop: () => { hush.abort(); return stop() }, finished }
  } catch (error) { prepared?.local.close(); db.close(); throw error }
}

if (import.meta.main) {
  try {
    if (process.argv[2] === 'prune') {
      using db = openVoiceDb(discord.stateDir, true)
      await roomChat(db, fetch, process.env.DISCORD_BOT_TOKEN ?? '', () => { process.exitCode = 1 }).prune()
    }
    else if (process.argv[2] === 'phrases') {
      const report = await prepareVoicePhrases(process.env)
      console.log(JSON.stringify(report))
      if (report.remaining) process.exitCode = 1
    }
    else if (process.argv[2] === 'settings') console.log(JSON.stringify({
      enabled: process.env.VOICE_ENABLED === '1', external: process.env.VOICE_EXTERNAL === '1',
      minutes: Number(process.env.VOICE_CALL_MINUTES ?? defaults.callMs / 60_000),
      monthlyMicros: Number(process.env.VOICE_MONTHLY_MICROS ?? defaults.monthlyMicros),
      experimentMicros: defaults.experimentMicros,
      Discord: '통화 음성과 음성방 대화 기록 30일, 글 요청, 확인 링크와 안내', AgentDesk: '주인 전사와 최근 나눈 말, 글 요청, 승인 및 상태 조회',
      Gemini: 'Decision 분류용 주인 전사와 최근 나눈 말과 에이전트 이름, 답변용 통화 대화 전체와 맡긴 일의 결과', 'Google Cloud TTS': '합성할 글(준비 문구 포함)', local: '말끝 판정과 전사용 음성 및 준비 문구 재전사',
    }))
    else {
      const voice = await startAssistant(process.env)
      if (voice) {
        process.once('SIGINT', voice.stop)
        process.once('SIGTERM', voice.stop)
        const report = await voice.finished
        console.log(JSON.stringify(report))
        if (report.failures) process.exitCode = 1
      }
    }
  } catch (error) {
    console.error(error instanceof ModelUnavailable ? '음성 모델을 준비하지 못했습니다. ' + error.message : '음성 연결 또는 저장소를 확인해 주세요.')
    process.exitCode = 1
  }
}
