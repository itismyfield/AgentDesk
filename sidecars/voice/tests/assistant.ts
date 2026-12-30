import { setImmediate } from 'node:timers/promises'
import { hostname } from 'node:os'
import { AudioPacket, AudioReceiveStream, EndBehaviorType, SpeakingMap, VoiceConnectionStatus } from '@discordjs/voice'
import type { GatewayReceivePayload } from 'discord-api-types/v10'
import { Encoder } from '@evan/opus'
import type { Transport } from '../src/gateway.ts'
import { startAssistant } from '../src/main.ts'

const id = (n: number) => String((BigInt(Date.now()) << 20n) + BigInt(n))
const owner = id(1), guild = id(2), channel = id(3), room = id(4)
export const settings = {
  VOICE_ENABLED: '1', VOICE_EXTERNAL: '1', VOICE_HOST: hostname(), VOICE_OWNER_ID: owner, VOICE_GUILD_ID: guild,
  VOICE_TEXT_CHANNEL_ID: channel, VOICE_CHANNEL_ID: room, VOICE_AGENT_ID: 'agent', VOICE_MODE: 'experiment',
  VOICE_EXPERIMENT_APPROVED: '1', VOICE_PREVIOUS_MICROS: '0', GEMINI_API_KEY: 'model', GOOGLE_TTS_KEY: 'speech', DISCORD_BOT_TOKEN: 'gateway',
  VOICE_API_ORIGIN: 'https://voice.invalid', VOICE_API_TOKEN: 'server',
}

export function lab(stateDir: string, room = settings.VOICE_CHANNEL_ID) {
  let receive: Parameters<Transport['open']>[0], ready: () => void, reconnect: () => void
  let stream: AudioReceiveStream, closed = false, disconnect: () => void
  const speaking = new SpeakingMap(), calls: string[] = [], notices: string[] = []
  const chat = new Map<string, string>(), subscriptions: string[] = []
  let nextMessage = 10
  const gateway: Transport = {
    stateDir,
    open(callback, failed) {
      receive = callback
      disconnect = failed
      calls.push('gateway')
      return { send: () => true, close() { closed = true } }
    },
    join(_, status) {
      calls.push('join')
      ready = () => status(VoiceConnectionStatus.Ready)
      reconnect = () => { status(VoiceConnectionStatus.Connecting); ready() }
      return {
        receiver: { speaking, subscribe: user => {
          subscriptions.push(user)
          return stream = new AudioReceiveStream({ end: { behavior: EndBehaviorType.Manual } })
        } },
        send: () => true, stop() {}, destroy() {},
      }
    },
  }
  function dispatch(t: string, d: object) { receive({ op: 0, t, d, s: 1 } as GatewayReceivePayload) }
  async function http(url: string, init: RequestInit) {
    const path = new URL(url).pathname
    calls.push(path)
    if (path.startsWith('/api/v10/channels/' + room + '/messages')) {
      const key = init.method === 'POST' ? id(nextMessage++) : path.split('/').at(-1)!
      if (init.method === 'DELETE') return new Response(null, { status: chat.delete(key) ? 204 : 404 })
      const body = JSON.parse(String(init.body))
      chat.set(key, body.content)
      return Response.json({ ...body, id: key, channel_id: room, author: { id: 'bot' } })
    }
    if (path === '/api/users') return Response.json({ users: [{ role: 'owner', discord_user_id: owner }] })
    if (path === '/api/discord/bindings') return Response.json({ bindings: [{ agentId: 'agent', channelId: channel }] })
    if (path === '/api/discord/channels/' + channel) return Response.json({ id: channel, type: 0, guild_id: guild })
    if (path === '/api/decision') return Response.json({ answer: 'research', confidence: 1 })
    if (path === '/api/agents') return Response.json({ agents: [{ id: 'agent', name: 'agent' }] })
    if (path === '/api/discord/send') {
      const body = JSON.parse(String(init.body))
      notices.push(body.content)
      return Response.json({ ...body, ok: true, message_id: id(6) })
    }
    if (path === '/v1beta/interactions') return new Response(null, { status: 429 })
    return new Response(null, { status: 404 })
  }
  return {
    speech: () => async function* () {
      calls.push('speech')
      yield { type: 'error' as const, status: 429, rejected: true }
    },
    gateway, http, calls, notices, chat, closed: () => closed, disconnect: () => disconnect(),
    models: () => ({
      async detect(pcm: Buffer): Promise<[number, Buffer][]> { return pcm.length ? [[1, pcm]] : [] },
      async end() { return true },
      async transcribe(pcm: Buffer) {
        if (pcm.some(Boolean)) process.send?.({ pcm: pcm.toString('hex') })
        return { text: '보고서 찾아줘', confidence: 1 }
      },
      close() {},
    }),
    async join(present = true) {
      receive({ op: 10, s: null, t: null, d: { heartbeat_interval: 600000 } })
      dispatch('READY', { user: { id: 'bot' } })
      dispatch('GUILD_CREATE', { id: guild, channels: [{ id: room, type: 2 }], voice_states: present ? [{ user_id: owner, channel_id: room }] : [] })
      await setImmediate()
      if (present && !closed) ready()
    },
    async arrive() {
      dispatch('VOICE_STATE_UPDATE', { guild_id: guild, user_id: owner, channel_id: room })
      await setImmediate()
      if (!closed) ready()
    },
    reconnect: () => reconnect(),
    guest() { speaking.emit('start', id(15)); return subscriptions.includes(id(15)) },
    speak() {
      const pcm = Int16Array.from({ length: 1920 }, (_, i) => 12000 * Math.sin(Math.floor(i / 2) / 10))
      speaking.emit('start', owner)
      stream.push(new AudioPacket(Buffer.from(new Encoder().encode(Buffer.from(pcm.buffer))), 0, 0, 1))
    },
    endSpeech() { speaking.emit('end', owner) },
    depart() { dispatch('VOICE_STATE_UPDATE', { guild_id: guild, user_id: owner, channel_id: null }) },
  }
}

if (import.meta.main) {
  const f = lab(process.argv[2])
  await startAssistant({ ...settings, VOICE_API_ORIGIN: process.argv[3] }, f.gateway, (url, init) =>
    url.endsWith('/handoff') ? fetch(url, init) : f.http(url, init), f.models, f.speech)
  await f.join()
  f.speak()
}
