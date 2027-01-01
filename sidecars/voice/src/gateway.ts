import type { DatabaseSync } from 'node:sqlite'
import { hostname, homedir } from 'node:os'
import { join } from 'node:path'
import {
  joinVoiceChannel, NetworkingStatusCode, VoiceConnectionStatus as Status,
  type DiscordGatewayAdapterLibraryMethods,
} from '@discordjs/voice'
import {
  GatewayIntentBits, GatewayOpcodes as Op, type GatewayReceivePayload, type GatewaySendPayload, type GatewayVoiceStateUpdate, type APIGuildMember,
} from 'discord-api-types/v10'
import { connectAudio, type AudioLink } from './audio.ts'
import { openVoiceDb } from './budget.ts'
import type { VoiceCall, VoiceEvent, VoiceFrame, VoiceStage } from './events.ts'

export interface Transport {
  stateDir: string
  open(receive: (packet: GatewayReceivePayload) => void, failed: () => void): {
    send(packet: GatewaySendPayload): boolean
    close(): void
  }
  join(options: Parameters<typeof joinVoiceChannel>[0], status: (state: Status) => void, failed: () => void): AudioLink
}

export const discord: Transport = {
  stateDir: join(homedir(), '.local', 'state', 'agentdesk-voice'),
  open(receive, failed) {
    const ws = new WebSocket('wss://gateway.discord.gg/?v=10&encoding=json')
    ws.onmessage = event => {
      try {
        receive(JSON.parse(event.data))
      } catch {
        failed()
      }
    }
    ws.onerror = ws.onclose = failed
    return {
      send(packet) {
        if (ws.readyState !== WebSocket.OPEN) return false
        ws.send(JSON.stringify(packet))
        return true
      },
      close() { ws.close() },
    }
  },
  join(options, status, failed) {
    const voice = joinVoiceChannel(options)
    function canSend() {
      if (voice.state.status !== Status.Ready) return false
      const network = voice.state.networking.state
      if (network.code !== NetworkingStatusCode.Ready) return false
      const dave = network.dave
      return !!(dave?.protocolVersion && dave.session?.ready && dave.session.canEncrypt)
    }
    function dave() {
      if (voice.state.status !== Status.Ready) return null
      const network = voice.state.networking.state
      if (network.code !== NetworkingStatusCode.Ready || !network.dave) return null
      const { dave } = network
      const available: unknown = dave['available']
      if (typeof available !== 'boolean') return null
      return { protocolVersion: dave.protocolVersion, encrypts: available && !!dave.session?.ready && !!dave.session.canEncrypt }
    }
    voice.on('error', failed)
    voice.on('stateChange', (prev, next) => {
      if (next.status === prev.status) return
      if (next.status === Status.Ready) {
        const network = next.networking.state
        if (network.code !== NetworkingStatusCode.Ready || !network.dave?.protocolVersion) return failed()
      }
      status(next.status)
    })
    if (voice.state.status === Status.Disconnected) queueMicrotask(failed)
    return {
      receiver: voice.receiver,
      send: packet => canSend() && voice.playOpusPacket(packet) === true,
      dave,
      stop() { voice.setSpeaking(false) },
      destroy() { if (voice.state.status !== Status.Destroyed) voice.destroy() },
    }
  },
}

const recoveryMs = 20_000

export function startVoice(
  env: NodeJS.ProcessEnv, emit: (event: VoiceEvent) => void, io: Transport = discord, store?: DatabaseSync, prepare?: (bot: string, ownerName?: string) => Promise<void>,
): VoiceCall | undefined {
  if (env.VOICE_ENABLED !== '1') return
  const { DISCORD_BOT_TOKEN: token, VOICE_GUILD_ID: guildId, VOICE_CHANNEL_ID: channelId } = env
  const [major, minor] = process.versions.node.split('.').map(Number)
  const supported = major > 24 || (major === 24 && minor >= 17)
  if (env.VOICE_HOST !== hostname() || !supported || !token || !guildId || !channelId || !/^\d+$/.test(guildId) || !/^\d+$/.test(channelId)) {
    emit({ type: 'error', stage: 'negotiation', fatal: true, generation: 0 })
    return
  }
  const bots = new Set<string>(), present = new Set<string>()
  const owner = env.VOICE_OWNER_ID
  let ownerName: string | undefined
  let db = store
  let self: string, session: string | undefined
  let conflict = false
  let link: ReturnType<Transport['join']> | undefined
  let audio: ReturnType<typeof connectAudio> | undefined
  let adapter: DiscordGatewayAdapterLibraryMethods | undefined
  let generation = 0
  let attempts = 0, decodeStalled = false
  let closed = false
  let entry: 'waiting' | 'joining' | undefined
  let leaving = false
  let sequence: number | null = null
  let acknowledged = true
  let heartbeat: NodeJS.Timeout | undefined
  let deadline: NodeJS.Timeout | undefined, stable: NodeJS.Timeout | undefined
  const stage = (): VoiceStage => generation || attempts ? 'reconnect' : 'negotiation'
  const socket = io.open(receive, () => fail(stage()))

  function armDeadline() {
    clearTimeout(deadline)
    deadline = setTimeout(() => fail(stage()), recoveryMs)
  }

  function detach() {
    clearTimeout(stable)
    if (!audio) return
    const current = audio
    audio = undefined
    current.close()
    emit({ type: 'left', generation })
  }

  function disconnect() {
    const current = link
    link = undefined
    detach()
    current?.destroy()
  }

  function leave() {
    if (closed) return
    closed = true
    clearTimeout(heartbeat)
    clearTimeout(deadline)
    disconnect()
    socket.close()
    if (!store) db?.close()
  }

  function fail(stage: VoiceStage) {
    if (closed) return
    emit({ type: 'error', stage, fatal: true, generation })
    leave()
  }

  function recovering() {
    detach()
    if (closed) return
    if (attempts >= 3) return fail('reconnect')
    armDeadline()
    emit({ type: 'reconnecting', generation, attempt: ++attempts })
  }

  function stalled() {
    decodeStalled = true
    emit({ type: 'error', stage: 'receive', fatal: false, generation })
    leaving = true
    recovering()
    disconnect()
  }

  function meet(id: string, member?: Partial<APIGuildMember>) {
    if (member?.user?.bot) bots.add(id)
    if (id === owner) ownerName = member?.nick ?? member?.user?.global_name ?? member?.user?.username ?? ownerName
  }

  function beginEntry() {
    if (owner && bots.has(owner)) return fail(stage())
    if (owner && !present.has(owner)) {
      if (!prepare || entry === 'joining') return fail(stage())
      entry = 'waiting'
      clearTimeout(deadline)
      return
    }
    if (entry === 'joining') return
    if (entry === 'waiting') armDeadline()
    entry = 'joining'
    if (!prepare) return enter()
    void prepare(self, ownerName).then(() => { if (!closed) enter() }).catch(() => fail(stage()))
  }

  function enter() {
    leaving = false
    const connection = io.join({
      guildId: guildId!, channelId: channelId!, selfDeaf: false, selfMute: false, daveEncryption: true,
      adapterCreator(methods) {
        adapter = methods
        return {
          sendPayload(packet: GatewayVoiceStateUpdate) {
            if (conflict) return false
            if (link && packet.d.channel_id !== null) {
              if (attempts >= 3) return false
              recovering()
              if (closed) return true
            }
            return socket.send(packet)
          },
          destroy() { adapter = undefined },
        }
      },
    }, status => {
      if (closed || connection !== link) return
      if (status === Status.Ready && !audio) {
        clearTimeout(deadline)
        const source = ++generation
        const current = () => !closed && connection === link && source === generation && audio !== undefined
        audio = connectAudio(connection, source, bots, event => {
          if (current() && event.type === 'frame') {
            clearTimeout(stable)
            attempts = 0; decodeStalled = false
          }
          emit(event)
        }, () => { if (current()) stalled() }, prepare ? owner : undefined)
        if (current() && attempts && !decodeStalled) stable = setTimeout(() => {
          if (current() && !decodeStalled) attempts = 0
        }, recoveryMs)
        emit({ type: 'joined', generation })
      } else if (status === Status.Disconnected || status === Status.Destroyed) {
        fail(stage())
      } else if (status === Status.Connecting && audio) {
        recovering()
      }
    }, () => {
      if (connection === link) fail(stage())
    })
    link = connection
  }

  function beat() {
    if (!socket.send({ op: Op.Heartbeat, d: sequence })) return fail(stage())
    acknowledged = false
  }

  function receive(packet: GatewayReceivePayload) {
    if (closed) return
    if (packet.op === Op.Hello) {
      try {
        db ??= openVoiceDb(io.stateDir, true)
        const now = Date.now()
        const reserve = db.prepare('INSERT INTO identifies SELECT ? WHERE (SELECT count(*) FROM identifies WHERE at>?)<20')
        if (heartbeat || !reserve.run(now, now - 86_400_000).changes) return fail('negotiation')
      } catch {
        return fail('negotiation')
      }
      const interval = packet.d.heartbeat_interval
      function tick() {
        if (!acknowledged) return fail(stage())
        beat()
        if (!closed) heartbeat = setTimeout(tick, interval)
      }
      heartbeat = setTimeout(tick, Math.random() * interval)
      if (!socket.send({
        op: Op.Identify,
        d: {
          token: token!, intents: GatewayIntentBits.Guilds | GatewayIntentBits.GuildVoiceStates,
          properties: { os: process.platform, browser: 'agentdesk', device: 'agentdesk' },
        },
      })) fail('negotiation')
    } else if (packet.op === Op.Heartbeat) beat()
    else if (packet.op === Op.HeartbeatAck) acknowledged = true
    else if (packet.op === Op.Dispatch) {
      sequence = packet.s
      if (packet.t === 'READY') {
        self = packet.d.user.id
        bots.add(self)
      } else if (packet.t === 'GUILD_CREATE') {
        if (packet.d.voice_states?.some(state => state.user_id === self && state.channel_id)) {
          conflict = true
          return fail(stage())
        }
        if (packet.d.id !== guildId) return
        if (link || !self) return fail(stage())
        if (prepare && !packet.d.channels?.some(c => c.id === channelId && c.type === 2)) return fail(stage())
        present.clear()
        for (const member of packet.d.members ?? []) meet(member.user.id, member)
        for (const state of packet.d.voice_states ?? []) {
          meet(state.user_id, state.member)
          if (state.channel_id === channelId) present.add(state.user_id)
        }
        beginEntry()
      } else if (packet.t === 'GUILD_DELETE' && packet.d.id === guildId) return fail(stage())
      else if (packet.t === 'VOICE_SERVER_UPDATE' && packet.d.guild_id === guildId) {
        adapter?.onVoiceServerUpdate(packet.d)
      } else if (packet.t === 'VOICE_STATE_UPDATE') {
        const state = packet.d
        if (state.user_id === self && state.channel_id) {
          if (!link || state.guild_id !== guildId || state.channel_id !== channelId || (session && session !== state.session_id)) {
            conflict = true
            return fail(stage())
          }
          session = state.session_id
        }
        if (state.guild_id !== guildId) return
        meet(state.user_id, state.member)
        if (state.user_id !== self) {
          const here = state.channel_id === channelId
          if (audio && !bots.has(state.user_id) && present.has(state.user_id) !== here)
            emit({ type: 'participant', generation, userId: state.user_id, present: here })
          if (here) present.add(state.user_id)
          else present.delete(state.user_id)
          if (entry && !audio && owner === state.user_id) beginEntry()
          return
        }
        if (leaving && state.channel_id === null) { session = undefined; enter() }
        else if (!leaving && state.channel_id !== channelId) fail(stage())
        else adapter?.onVoiceStateUpdate(state)
      }
    } else fail(stage())
  }

  armDeadline()
  return {
    play: frame => audio?.play(frame) ?? false,
    stopPlayback: () => audio?.stop(),
    leave,
  }
}

interface RoundtripReport {
  sent: boolean
  latencyMs: number | null
  errors: Record<VoiceStage, number>
}

export function roundtrip(env: NodeJS.ProcessEnv, report: (result: RoundtripReport) => void, io: Transport = discord) {
  const errors = { negotiation: 0, receive: 0, send: 0, reconnect: 0 }
  const summary: RoundtripReport = { sent: false, latencyMs: null, errors }
  let call: VoiceCall | undefined
  let clip: VoiceFrame | undefined
  let length = 0
  let started = 0
  let timeout: NodeJS.Timeout | undefined
  let finished = false
  let playing = false

  function finish() {
    if (finished) return
    finished = true
    clearTimeout(timeout)
    call?.leave()
    report(summary)
  }

  function observe(event: VoiceEvent) {
    if (finished) return
    if (event.type === 'error') {
      errors[event.stage]++
      if (event.fatal) finish()
    } else if (event.type === 'joined') {
      timeout = setTimeout(() => { errors.receive++; finish() }, 30_000)
    } else if (event.type === 'left') {
      clearTimeout(timeout)
      clip = undefined
    } else if (event.type === 'frame' && !playing) {
      if (!clip) {
        started = performance.now()
        length = 0
        clip = { generation: event.generation, userId: event.userId, pcm16: Buffer.alloc(160_000) }
      }
      if (clip.userId === event.userId) length += event.pcm16.copy(clip.pcm16, length)
    } else if (event.type === 'speechEnd' && clip?.userId === event.userId) {
      clearTimeout(timeout)
      playing = call!.play({ ...clip, pcm16: clip.pcm16.subarray(0, length), microphone: true })
      clip = undefined
      if (!playing) { errors.send++; finish() }
    } else if (event.type === 'sent') {
      summary.latencyMs = Math.round(performance.now() - started)
    } else if (event.type === 'playbackStopped') {
      if (event.reason === 'interrupted') errors.reconnect++
      summary.sent = event.reason === 'finished'
      finish()
    }
  }

  try {
    call = startVoice(env, observe, io)
    if (call) return finish
  } catch {
    errors.negotiation++
    finish()
  }
}

if (import.meta.main) {
  const finish = roundtrip(process.env, summary => {
    console.log(JSON.stringify(summary))
    if (!summary.sent) process.exitCode = 1
  })
  if (finish) {
    process.once('SIGINT', finish)
    process.once('SIGTERM', finish)
  }
}
