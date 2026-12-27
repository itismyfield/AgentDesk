import type { VoiceEvent } from './events.ts'

export interface Transcript { text: string; confidence: number | null }
export interface ListenModels {
  warm(): Promise<boolean>
  complete(pcm: Buffer): Promise<boolean>
  transcribe(pcm: Buffer): Promise<Transcript>
}
export interface ListenConsent { verified: boolean; local: boolean; external: boolean; record: boolean }
type Source = { generation: number; userId: string; utterance: number }
export type ListenResult<D> =
  | (Source & { type: 'record'; text: string; expiresAt: number })
  | (Source & { type: 'request'; text: string; confidence: number; draft: D })
  | (Source & { type: 'clarify' })

const normal = (s: string) => s.normalize('NFKC').toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
function echo(text: string, playing: string) {
  const a = normal(text), b = normal(playing)
  if (!a || !b) return false
  if (a === b || (a.length >= 3 && b.includes(a))) return true
  const pairs = (s: string) => new Set(Array.from({ length: s.length - 1 }, (_, i) => s.slice(i, i + 2)))
  const x = pairs(a), y = pairs(b)
  return x.size + y.size > 0 && 2 * [...x].filter(k => y.has(k)).length / (x.size + y.size) >= 0.8
}

export function createListener<D>(options: {
  ownerId: string
  consent(userId: string, generation: number): ListenConsent | undefined
  models: ListenModels
  classify(text: string, signal: AbortSignal): Promise<D>
  emit(event: ListenResult<D>): void
}) {
  type Input = {
    chunks: Buffer[]; bytes: number; quiet: number; blocked: boolean; probed: boolean
    echoes: Set<string>; pending?: AbortController
  }
  const inputs = new Map<string, Input>()
  let generation = 0, active = false, ready = false, utterance = 0
  let playing = '', echoUntil = 0, armed = false
  const permission = (id: string) => {
    try { const c = options.consent(id, generation); return c?.verified === true && c.local === true ? c : undefined } catch { return undefined }
  }
  const external = (id: string) => !!id && id === options.ownerId && permission(id)?.external === true
  function reset() {
    for (const input of inputs.values()) input.pending?.abort()
    inputs.clear()
    active = ready = false
    playing = ''; echoUntil = 0; armed = false
  }
  function revoke(id: string) {
    const input = inputs.get(id)
    input?.pending?.abort()
    if (input || inputs.size < 16) inputs.set(id, { chunks: [], bytes: 0, quiet: 0, probed: false, echoes: new Set(), blocked: true })
  }
  async function finish(id: string, input: Input) {
    if (input.pending || input.probed || input.blocked || !input.bytes || !ready || !permission(id)) return
    const pending = new AbortController()
    input.pending = pending
    input.probed = true
    const source = { generation, userId: id, utterance: ++utterance }
    const current = () => active && ready && generation === source.generation &&
      inputs.get(id) === input && input.pending === pending && !pending.signal.aborted && !!permission(id)
    const pcm = Buffer.concat(input.chunks)
    try {
      const endpoint = Promise.resolve().then(() => current() && options.models.complete(pcm))
        .then(complete => { if (!complete) pending.abort(); return complete })
      const transcript = options.models.transcribe(pcm).then(async result => {
        if (!current() || !result.text.trim() || [...input.echoes].some(s => !s || echo(result.text, s))) return
        const confidence = result.confidence
        const sure = typeof confidence === 'number' && Number.isFinite(confidence) && confidence >= 0.8 && confidence <= 1
        if (!external(id) || !sure) return { result, draft: undefined }
        return { result, draft: { value: await options.classify(result.text, pending.signal) } }
      })
      const [complete, candidate] = await Promise.all([endpoint, transcript])
      if (!current() || complete !== true) return
      if (candidate && permission(id)?.record === true)
        options.emit({ ...source, type: 'record', text: candidate.result.text, expiresAt: Date.now() + 30 * 86_400_000 })
      if (!current()) return
      inputs.delete(id)
      if (!candidate || !external(id)) return
      const { result, draft } = candidate
      if (!draft) options.emit({ ...source, type: 'clarify' })
      else options.emit({ ...source, type: 'request', text: result.text, confidence: result.confidence!, draft: draft.value })
    } catch {
      if (current()) inputs.delete(id)
    } finally {
      if (input.pending === pending) { input.pending = undefined; if (!permission(id) && inputs.get(id) === input) inputs.delete(id) }
    }
  }
  function observe(event: VoiceEvent) {
    if (event.type === 'joined') {
      if (event.generation <= generation) return
      reset()
      generation = event.generation
      active = true
      void Promise.resolve().then(() => options.models.warm()).then(ok => {
        if (active && generation === event.generation) ready = ok === true
      }).catch(() => {})
      return
    }
    if (!active || event.generation !== generation) return
    if (event.type === 'left' || event.type === 'reconnecting' || (event.type === 'error' && event.fatal)) return reset()
    if (event.type === 'sent') { if (!armed) playing = ''; armed = false; echoUntil = Infinity }
    if (event.type === 'playbackStopped') { armed = false; echoUntil = performance.now() + 1000 }
    if (event.type === 'speechEnd') {
      const input = inputs.get(event.userId)
      if (input?.blocked) inputs.delete(event.userId)
      else if (input) void finish(event.userId, input)
    }
    if (event.type !== 'frame') return
    const { userId: id, pcm16: pcm } = event
    if (!inputs.has(id) && inputs.size >= 16) return
    if (!ready || !permission(id)) return revoke(id)
    if (!pcm.length || pcm.length % 2 || pcm.length > 32_000) return revoke(id)
    let input = inputs.get(id)
    if (!input) inputs.set(id, input = { chunks: [], bytes: 0, quiet: 0, probed: false, echoes: new Set(), blocked: false })
    if (input.blocked) return
    let power = 0
    for (let i = 0; i < pcm.length; i += 2) power += pcm.readInt16LE(i) ** 2
    const voiced = power * 2 / pcm.length >= 500 ** 2
    if (voiced) {
      input.pending?.abort()
      input.pending = undefined
      input.quiet = 0
      input.probed = false
    } else if (input.pending || input.probed || !input.bytes) return
    else input.quiet += pcm.length
    if (input.bytes + pcm.length > 960_000) return revoke(id)
    input.chunks.push(Buffer.from(pcm))
    input.bytes += pcm.length
    if (performance.now() <= echoUntil) input.echoes.add(playing)
    if (input.quiet >= 6400) void finish(id, input)
  }
  return {
    observe, revoke,
    playback(text?: string) {
      if (text !== undefined) { playing = text; armed = true; echoUntil = Infinity }
      else { armed = false; echoUntil = performance.now() + 1000 }
    },
  }
}
