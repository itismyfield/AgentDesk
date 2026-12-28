import { hostname } from 'node:os'
import { defaults, openVoiceDb, prune, VoiceBudget } from './budget.ts'
import { connectVoice, voiceAuthority } from './connect.ts'
import type { VoiceCall, VoiceEvent } from './events.ts'
import { discord, startVoice } from './gateway.ts'
import { modelConfig, price } from './model_config.ts'
import { snowflake, type Api } from './results.ts'
import { voiceTransport } from './transport.ts'

type Models = Parameters<typeof connectVoice>[1]['models']
const goodbye = '음성 사용 한도에 도달해 통화를 마칠게요. 진행 중인 작업은 글방에서 확인해 주세요.'

export async function startAssistant(env: NodeJS.ProcessEnv, gateway = discord, http: Api = fetch, models?: Models) {
  if (env.VOICE_ENABLED !== '1' || env.VOICE_EXTERNAL !== '1') return
  const { VOICE_GUILD_ID: guildId, VOICE_OWNER_ID: ownerId, VOICE_TEXT_CHANNEL_ID: channelId,
    VOICE_AGENT_ID: agentId, VOICE_API_ORIGIN: origin, VOICE_API_TOKEN: token, GEMINI_API_KEY: key } = env
  if (env.VOICE_HOST !== hostname() || !env.DISCORD_BOT_TOKEN || !token || !key || !agentId ||
      !snowflake(guildId) || !snowflake(ownerId) || !snowflake(channelId) || !snowflake(env.VOICE_CHANNEL_ID) ||
      !origin || new URL(origin).origin !== origin || !/^(https:\/\/|http:\/\/127\.0\.0\.1:)/.test(origin))
    throw new Error('invalid voice settings')
  const config = modelConfig(JSON.parse(env.VOICE_MODELS ?? '{}'))
  for (const name of [config.model, config.tts, 'gemini-decision-2'] as const) price(name, Date.now())
  const experiment = env.VOICE_MODE === 'experiment'
  if (experiment ? env.VOICE_EXPERIMENT_APPROVED !== '1' || !env.VOICE_PREVIOUS_MICROS?.trim() : env.VOICE_MODE !== 'normal')
    throw new Error('voice mode and cost approval required')
  const api: Api = async (path, init) => {
    const headers = new Headers(init.headers)
    headers.set('authorization', 'Bearer ' + token)
    return http(origin + path, { ...init, headers, redirect: 'error', signal: init.signal ?? AbortSignal.timeout(10_000) })
  }
  async function get<T>(path: string) {
    const response = await api(path, {})
    if (response.status === 401 || response.status === 403) { if (call && !stopped) fatal() }
    if (!response.ok) throw new Error('voice target unavailable')
    return await response.json() as T
  }
  const db = openVoiceDb(gateway.stateDir, true)
  let call: VoiceCall | undefined, session: ReturnType<typeof connectVoice> | undefined
  let authority: ReturnType<typeof voiceAuthority> | undefined
  let timer: NodeJS.Timeout | undefined, hourly: NodeJS.Timeout | undefined, refresh: NodeJS.Timeout | undefined
  let stopped = false, limitReached = false, failures = 0, closing = Promise.resolve()
  const done = Promise.withResolvers<void>()
  function failed() { failures++ }
  function detach() {
    const previous = session
    session = undefined
    if (previous) closing = Promise.all([closing, previous.leave()]).then(() => {}, failed)
  }
  async function stop(limit = false) {
    if (stopped) return done.promise
    stopped = true
    limitReached = limit
    clearTimeout(timer)
    clearInterval(hourly)
    clearInterval(refresh)
    const announce = limit && session && !authority?.signal.aborted
    authority?.close()
    detach()
    try { call?.leave() } catch { failed() }
    if (announce) {
      const body = JSON.stringify({ bot: 'notify', channel_id: channelId, content: goodbye })
      await api('/api/discord/send', { method: 'POST', headers: { 'content-type': 'application/json' }, body })
        .then(r => { if (!r.ok) failed() }, failed)
    }
    await closing
    done.resolve()
  }
  function fatal() { failed(); void stop() }
  try {
    const budget = new VoiceBudget(db, {
      onLimit: () => void stop(true),
      monthlyMicros: Number(env.VOICE_MONTHLY_MICROS ?? defaults.monthlyMicros),
      callMs: env.VOICE_CALL_MINUTES === undefined ? defaults.callMs : Number(env.VOICE_CALL_MINUTES) * 60_000,
      experiment: experiment ? { approved: true, previousMicros: Number(env.VOICE_PREVIOUS_MICROS) } : undefined,
    })
    const channel = await get<{ id: string; guild_id: string; parent_id?: string; type: number }>('/api/discord/channels/' + channelId)
    const thread = [10, 11, 12].includes(channel.type)
    const parentId = thread ? channel.parent_id : undefined
    if (channel.id !== channelId || channel.guild_id !== guildId || (thread ? !snowflake(parentId) : ![0, 5].includes(channel.type)))
      throw new Error('invalid voice target')
    async function verify() {
      const checked = (ok: boolean) => { if (!ok && call && !stopped) fatal(); return ok }
      const [owner, route] = await Promise.all([
        get<{ users: { role: string; discord_user_id: string }[] }>('/api/users')
          .then(a => checked(a.users.some(u => u.role === 'owner' && u.discord_user_id === ownerId))),
        get<{ bindings: { agentId: string; channelId: string }[] }>('/api/discord/bindings').then(r => {
          const matches = r.bindings.filter(b => b.channelId === (parentId ?? channelId))
          return checked(matches.length === 1 && matches[0].agentId === agentId)
        }),
      ])
      return owner && route
    }
    if (!await verify()) throw new Error('voice authority lost')
    const permission = authority = voiceAuthority(verify, () => session?.suspend(), fatal)
    const checked: Api = async (path, init) => {
      if (path.endsWith('/close')) return api(path, init)
      const signal = AbortSignal.any([permission.signal, ...(init.signal ? [init.signal] : [])])
      signal.throwIfAborted()
      if (init.method === 'POST' && path !== '/api/decision' && !await permission.check()) throw new Error('voice authority unavailable')
      signal.throwIfAborted()
      return api(path, { ...init, signal })
    }
    const { interaction } = voiceTransport((path, body, signal) => {
      signal = AbortSignal.any([signal, permission.signal])
      signal.throwIfAborted()
      return http('https://generativelanguage.googleapis.com' + path, {
        method: 'POST', redirect: 'error', signal, body: JSON.stringify(body),
        headers: { 'content-type': 'application/json', 'x-goog-api-key': key, 'Api-Revision': '2026-05-20' },
      })
    })
    const binding = { guildId, channelId, parentId, ownerId, agentId, ownerVerified: true, externalConsent: true, callId: budget.callId }
    function receive(event: VoiceEvent) {
      if (stopped) return
      if (event.type === 'error' && event.fatal) return fatal()
      if (event.type === 'participant' && event.userId === ownerId && !event.present) return void stop()
      if (event.type === 'left') return detach()
      if (event.type === 'joined') {
        if (permission.signal.aborted) return fatal()
        session = connectVoice({ ...binding, generation: event.generation }, {
          budget, call: call!, config, split: env.VOICE_SPLIT !== '0', api: checked, interaction,
          models, failed, authorized: () => !stopped, authority: () => permission.signal,
        })
      }
      void session?.receive(event).catch(fatal)
    }
    call = startVoice(env, receive, gateway, db)
    if (!call) throw new Error('voice gateway unavailable')
    timer = setTimeout(() => void stop(true), budget.remaining())
    hourly = setInterval(() => { try { prune(db) } catch { fatal() } }, 3_600_000)
    refresh = setInterval(() => { void permission.check().catch(fatal) }, 10_000)
    const finished = done.promise.then(() => {
      try { return { failures, limitReached, totals: budget.totals(), usage: budget.usage() } } finally { db.close() }
    })
    return { stop: () => stop(), finished }
  } catch (error) { db.close(); throw error }
}

if (import.meta.main) {
  try {
    if (process.argv[2] === 'prune') openVoiceDb(discord.stateDir, true).close()
    else if (process.argv[2] === 'settings') console.log(JSON.stringify({
      enabled: process.env.VOICE_ENABLED === '1', external: process.env.VOICE_EXTERNAL === '1',
      minutes: Number(process.env.VOICE_CALL_MINUTES ?? defaults.callMs / 60_000),
      monthlyMicros: Number(process.env.VOICE_MONTHLY_MICROS ?? defaults.monthlyMicros),
      experimentMicros: defaults.experimentMicros,
      Discord: '통화 음성, 글 요청, 확인 링크와 안내', AgentDesk: '주인 전사와 최근 나눈 말, 글 요청, 승인 및 상태 조회',
      Gemini: 'Decision 분류용 주인 전사와 최근 나눈 말, 답변용 통화 대화 전체, 합성할 글', local: '말끝 판정과 전사용 음성',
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
  } catch { console.error('음성 연결 또는 저장소를 확인해 주세요.'); process.exitCode = 1 }
}
