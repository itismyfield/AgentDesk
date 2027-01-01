import http2 from 'node:http2'
import { speechVoice, ttsFrameBytes, ttsSampleRate, type VoiceTransport } from './model_config.ts'
import type { Utterance, VoiceScope } from './classify.ts'

export type ClipPart = 'first' | 'rest' | 'whole' | 'phrase'
export interface SpokenClip { text: string; pcm16: Buffer; part?: ClipPart; stream?: 'chunk' | 'end' }
export type Synthesis = { clip: SpokenClip } | { error: 'rate-limit' | 'external' | 'cancelled' }
export const maxTextBytes = 5000

function varint(value: number) {
  const out = []
  for (; value > 127; value >>>= 7) out.push(value & 127 | 128)
  return Buffer.from([...out, value])
}
const field = (id: number, value: Buffer | string) => {
  const body = Buffer.from(value)
  return Buffer.concat([varint(id << 3 | 2), varint(body.length), body])
}
const number = (id: number, value: number) => Buffer.concat([varint(id << 3), varint(value)])
function message(body: Buffer) {
  const head = Buffer.alloc(5)
  head.writeUInt32BE(body.length, 1)
  return Buffer.concat([head, body])
}
const pcmEncoding = 7
const opening = message(field(1, Buffer.concat([
  field(1, Buffer.concat([field(1, 'ko-KR'), field(2, speechVoice)])),
  field(4, Buffer.concat([number(1, pcmEncoding), number(2, ttsSampleRate)])),
])))

function audioOf(body: Buffer) {
  let at = 0
  const next = () => {
    let value = 0, shift = 0, byte
    do { byte = body[at++]; value += (byte & 127) * 2 ** shift; shift += 7 } while (byte & 128)
    return value
  }
  const audio: Buffer[] = []
  while (at < body.length) {
    const tag = next()
    if ((tag & 7) !== 2) throw new Error('unexpected speech message')
    const length = next()
    if (tag >> 3 === 1) audio.push(body.subarray(at, at + length))
    at += length
  }
  return Buffer.concat(audio)
}

export function googleSpeech(key: string, origin = 'https://texttospeech.googleapis.com'): VoiceTransport['speech'] {
  let session: http2.ClientHttp2Session | undefined, active = 0
  function connected() {
    if (session && !session.closed && !session.destroyed) return session
    const opened = session = http2.connect(origin)
    opened.on('error', () => {})
    opened.setTimeout(60_000, () => opened.close())
    return opened
  }
  return async function* (text, signal) {
    signal.throwIfAborted()
    const link = connected()
    active++
    link.ref()
    try {
      const stream = link.request({ ':method': 'POST', ':path': '/google.cloud.texttospeech.v1.TextToSpeech/StreamingSynthesize',
        'content-type': 'application/grpc', te: 'trailers', 'x-goog-api-key': key }, { signal })
      stream.setTimeout(5000, () => stream.destroy(new Error('speech stalled')))
      let status = '', heard = false, pending: Buffer = Buffer.alloc(0)
      const settled = (headers: http2.IncomingHttpHeaders) => { status = String(headers['grpc-status'] ?? status) }
      stream.on('response', settled).on('trailers', settled).on('error', () => {})
      stream.write(opening)
      stream.end(message(field(2, field(1, text))))
      for await (const chunk of stream) {
        pending = Buffer.concat([pending, chunk])
        while (pending.length >= 5 && pending.length >= 5 + pending.readUInt32BE(1)) {
          const end = 5 + pending.readUInt32BE(1), pcm16 = audioOf(pending.subarray(5, end))
          pending = pending.subarray(end)
          if (pcm16.length) { heard = true; yield { type: 'audio', pcm16 } }
        }
      }
      if (status !== '0') yield { type: 'error', status: status === '8' ? 429 : 502, rejected: !!status && !heard }
    } finally { if (!--active) link.unref() }
  }
}

export async function synthesize(scope: VoiceScope, u: Utterance, text: string, io: Pick<VoiceTransport, 'speech'>,
  { signal: requestSignal, play }: { signal?: AbortSignal; play?: (clip: SpokenClip) => void } = {}): Promise<Synthesis> {
  if (!text.trim() || !scope.accepts(u) || requestSignal?.aborted) return { error: 'cancelled' }
  if (Buffer.byteLength(text) > maxTextBytes) return { error: 'external' }
  let bytes = 0
  const frames: Buffer[] = []
  let pending: Buffer = Buffer.alloc(0)
  try {
    const { signal, settle } = scope.begin(u, speechVoice, text, requestSignal)
    for await (const evt of io.speech(text, signal)) {
      if (evt.type === 'error') {
        settle(undefined, evt.status, evt.rejected && !bytes)
        if (signal.aborted || !scope.accepts(u)) return { error: 'cancelled' }
        return { error: evt.status === 429 ? 'rate-limit' : 'external' }
      }
      if (signal.aborted || !scope.accepts(u)) return { error: 'cancelled' }
      if ((bytes += evt.pcm16.length) > 21_000_000) return { error: 'external' }
      frames.push(evt.pcm16)
      if (!play) continue
      pending = Buffer.concat([pending, evt.pcm16])
      const length = pending.length - pending.length % ttsFrameBytes
      if (length) play({ text, pcm16: pending.subarray(0, length), stream: 'chunk' })
      pending = pending.subarray(length)
    }
    settle({ inputTokens: [...text].length, outputTokens: 0, thoughtTokens: 0, audioMs: bytes * 1000 / (ttsSampleRate * 2) })
    if (!scope.accepts(u) || requestSignal?.aborted) return { error: 'cancelled' }
    if (!bytes || bytes % 2) return { error: 'external' }
    play?.({ text, pcm16: pending, stream: 'end' })
    return { clip: { text, pcm16: Buffer.concat(frames) } }
  } catch { return scope.accepts(u) && !requestSignal?.aborted ? { error: 'external' } : { error: 'cancelled' } }
}
