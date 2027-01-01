import type { AudioPacket, AudioReceiveStream, VoiceReceiver } from '@discordjs/voice'
import { Decoder, Encoder } from '@evan/opus'
import type { DaveState, PlaybackEnd, VoiceEvent, VoiceFrame } from './events.ts'
import { ttsSampleRate } from './model_config.ts'

const silence = Buffer.from([0xf8, 0xff, 0xfe])

export interface AudioLink {
  receiver: Pick<VoiceReceiver, 'speaking' | 'subscribe'>
  send(packet: Buffer): boolean
  dave?(): DaveState | null
  stop(): void
  destroy(): void
}

function* encode(pcm16: Buffer, rate: number, tail: boolean, encoder: Encoder) {
  const samples = rate / 50, factor = 48000 / rate
  const stereo = Buffer.alloc(960 * 4)
  for (let offset = 0; offset < pcm16.length; offset += samples * 2) {
    stereo.fill(0)
    for (let i = 0; i < samples && offset + i * 2 < pcm16.length; i++) {
      const pos = offset + i * 2
      const a = pcm16.readInt16LE(pos)
      const b = pos + 2 < pcm16.length ? pcm16.readInt16LE(pos + 2) : a
      for (let k = 0; k < factor; k++) {
        const sample = Math.round(a + (b - a) * k / factor)
        stereo.writeInt16LE(sample, (i * factor + k) * 4)
        stereo.writeInt16LE(sample, (i * factor + k) * 4 + 2)
      }
    }
    yield Buffer.from(encoder.encode(stereo))
  }
  if (tail) for (let i = 0; i < 5; i++) yield silence
}

export function connectAudio(
  link: AudioLink, generation: number, bots: Set<string>,
  emit: (event: VoiceEvent) => void, stalled: () => void, owner?: string,
) {
  const { speaking } = link.receiver
  const inputs = new Map<string, {
    stream: AudioReceiveStream
    deadline: NodeJS.Timeout
    decoded: boolean
  }>()
  let playback: { userId: string; timer: NodeJS.Timeout } | undefined
  let encoder: Encoder | undefined
  let firstSentDave: DaveState | null | undefined

  const watch = () => setTimeout(stalled, 6000)

  function daveAtFirstSend() {
    if (firstSentDave === undefined) {
      try { firstSentDave = link.dave?.() ?? null } catch { firstSentDave = null }
    }
    return firstSentDave
  }

  function start(userId: string) {
    if ((owner && owner !== userId) || bots.has(userId) || inputs.has(userId)) return
    const stream = link.receiver.subscribe(userId)
    const input = { stream, deadline: watch(), decoded: false }
    inputs.set(userId, input)
    emit({ type: 'speechStart', generation, userId })
    let decoder: Decoder | undefined
    let ssrc: number | undefined
    function failed() {
      if (inputs.get(userId) === input) emit({ type: 'error', generation, stage: 'receive', fatal: false })
    }
    stream.on('error', failed)
    stream.on('data', (packet: AudioPacket) => {
      if (inputs.get(userId) !== input || !packet.payload.length || packet.payload.equals(silence)) return
      let pcm16: Buffer
      try {
        if (!decoder || packet.ssrc !== ssrc) {
          decoder = new Decoder({ sample_rate: 16000, channels: 1 })
          ssrc = packet.ssrc
        }
        pcm16 = Buffer.from(decoder.decode(packet.payload))
        if (!pcm16.length) return
      } catch {
        return failed()
      }
      input.decoded = true
      clearTimeout(input.deadline)
      input.deadline = watch()
      emit({ type: 'frame', generation, userId, pcm16 })
    })
  }

  function end(userId: string) {
    const input = inputs.get(userId)
    if (!input) return
    inputs.delete(userId)
    clearTimeout(input.deadline)
    input.stream.destroy()
    if (input.decoded) emit({ type: 'speechEnd', generation, userId })
  }

  function stop(reason: PlaybackEnd = 'interrupted', keep = false) {
    if (!encoder) return
    const stopped = playback
    playback = undefined
    clearInterval(stopped?.timer)
    if (!keep) { encoder = undefined; link.stop() }
    if (stopped) emit({ type: 'playbackStopped', generation, userId: stopped.userId, reason })
  }

  function play({ userId, pcm16, generation: source, microphone, stream }: VoiceFrame) {
    const rate = microphone ? 16000 : ttsSampleRate, frameBytes = rate * 2 / 50
    if (source !== generation || playback || (!pcm16.length && stream !== 'end') || pcm16.length % 2
        || (stream === 'chunk' && pcm16.length % frameBytes)) return false
    encoder ??= new Encoder({ sample_rate: 48000, channels: 2 })
    const packets = encode(pcm16, rate, stream !== 'chunk', encoder)
    let first = true
    let acceptedBytes = 0
    const timer = setInterval(() => {
      let packet
      try {
        packet = packets.next()
        if (!packet.done && !link.send(packet.value)) throw new Error()
      } catch {
        emit({ type: 'error', generation, stage: 'send', fatal: false })
        return stop('failed')
      }
      if (packet.done) return stop('finished')
      if (first) emit({ type: 'sent', generation, userId, dave: daveAtFirstSend() })
      first = false
      if (acceptedBytes < pcm16.length) {
        acceptedBytes = Math.min(pcm16.length, acceptedBytes + frameBytes)
        emit({ type: 'playbackProgress', generation, userId, acceptedBytes })
      }
      if (stream === 'chunk' && acceptedBytes === pcm16.length) stop('finished', true)
    }, 20)
    playback = { userId, timer }
    return true
  }

  speaking.on('start', start)
  speaking.on('end', end)
  for (const userId of speaking.users.keys()) start(userId)
  return {
    play, stop,
    close() {
      speaking.off('start', start)
      speaking.off('end', end)
      for (const input of inputs.values()) {
        clearTimeout(input.deadline)
        input.stream.destroy()
      }
      inputs.clear()
      stop()
    },
  }
}
