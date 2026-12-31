import { randomUUID } from 'node:crypto'
import { mkdtempDisposableSync, readFileSync } from 'node:fs'
import { mock } from 'node:test'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setImmediate } from 'node:timers/promises'
import { openVoiceDb, VoiceBudget } from '../src/budget.ts'
import { prepareModels } from '../src/listen.ts'
import { connectVoice } from '../src/connect.ts'
import type { VoiceFrame } from '../src/events.ts'

export type Line = { id: string; at: number; length: number; text: string; intent: string; guest?: boolean; unfinished?: boolean; decideMs?: number; reply?: (input: string) => string }
export type Sound = { from: number; to: number; text: string; done: boolean }
const snow = (n: number) => String((BigInt(Date.UTC(2026, 11, 11) - 1420070400000) << 22n) + BigInt(n))
const owner = snow(1), channel = snow(2), job = snow(3)
const usage = { total_input_tokens: 1, total_output_tokens: 1, total_tokens: 2 }

export async function talk(lines: Line[], seconds: number, slow = {}) {
  const wait = { transcribe: 200, decide: 300, write: 2500, speak: 500, detect: 0, window: 0, ...slow }
  mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-talk-'))
  using db = openVoiceDb(dir.path)
  const sounds: Sound[] = [], posts: { bot: string; content: string }[] = [], cancels: object[] = [], handoffs: object[] = [], requests: number[] = []
  let carry: Buffer = Buffer.alloc(0)
  const texts: string[] = [], decisions: Record<string, unknown>[] = []
  let now = 0, playing: { frame: VoiceFrame; sent: number } | undefined
  const later = (ms: number) => new Promise<void>(resolve => { setTimeout(resolve, ms) })
  const said = new Map<string, Line[]>()
  const find = (text: string) => text.split('\n').flatMap(part => said.get(part)?.slice(-1) ?? [])
  async function api(path: string, init: RequestInit) {
    const body = init.body && JSON.parse(String(init.body))
    if (path === '/api/decision' && body.options.some(([key]: string[]) => key === 'pay')) {
      await later(wait.decide)
      return Response.json({ answer: /지워|지우|삭제|결제/.test(body.state.utterance) ? 'delete' : 'none', confidence: 1 })
    }
    if (path === '/api/decision') {
      const { intent, decideMs = wait.decide } = find(body.state.utterance ?? body.state)[0]
      await later(decideMs)
      return Response.json({ answer: body.options.some(([key]: string[]) => key === intent) ? intent : 'chat', confidence: 1 })
    }
    if (path.endsWith('/handoff') && body.select_only) return Response.json({ ok: true, to_agent_id: 'agent' })
    if (path.endsWith('/handoff')) { handoffs.push(body); return Response.json({ ok: true, to_agent_id: 'agent', origin_id: body.origin_id }) }
    if (path === '/api/discord/send') { posts.push(body); return Response.json({ ok: true, ...body, message_id: job }) }
    if (path === '/api/decisions') {
      const at = now
      decisions.push({ ...body, ok: true, multiple: false, request_id: randomUUID(), target_channel_id: channel, logical_channel_id: channel,
        publication: 'disabled', forum_thread_id: snow(5), closed_at: null, selected_option: null,
        get lifecycle() { return now > at + (decisions[0].ref === body.ref ? 30_000 : 3600) ? 'closed' : 'open' } })
    }
    if (path.startsWith('/api/decisions')) return Response.json(decisions.at(-1))
    if (path.endsWith('/cancel')) { cancels.push(body); return Response.json({ ok: true }) }
    if (path === '/api/agents') return Response.json({ agents: [{ id: 'agent', name: 'agent' }] })
    if (path.endsWith('/watcher-state'))
      return Response.json({ mailbox_active_user_msg_id: job, relay_health: { channel_id: channel, active_turn: 'foreground' } })
    return new Response(null, { status: 404 })
  }
  const session: ReturnType<typeof connectVoice> = connectVoice({ callId: 'call', ownerId: owner, generation: 1, channelId: channel, roomId: snow(7), guildId: snow(6), agentId: 'agent',
    ownerVerified: true, externalConsent: true }, {
    api, budget: new VoiceBudget(db), authorized: () => true, failed() {},
    call: { leave() {}, stopPlayback() {
      const previous = playing
      playing = undefined
      if (previous) void session.receive({ type: 'playbackStopped', generation: 1, userId: previous.frame.userId, reason: 'interrupted' })
    }, play(frame) { playing = { frame, sent: 0 }; return true } },
    async *interaction(_, request, signal) {
      await later(wait.write)
      const asked = find(JSON.parse(request.input).request)
      yield { type: 'text', text: asked.map(line => line.reply?.(request.input) ?? `${line.id} 답이야. ${line.id} 끝이야.`).join(' ') }
      if (!signal.aborted) yield { type: 'complete', usage }
    },
    async *speech(text) {
      requests.push(now)
      await later(wait.speak)
      yield { type: 'audio', pcm16: Buffer.from(new Int16Array(text.length * 2400).fill(texts.push(text)).buffer) }
    },
    prepared: prepareModels({
      async detect(pcm: Buffer): Promise<[number, Buffer][]> {
        if (now && wait.detect) await later(wait.detect)
        if (now && wait.window) {
          carry = Buffer.concat([carry, pcm])
          if (!carry.length || (pcm.length && carry.length < wait.window)) return []
          pcm = carry.subarray(0, wait.window)
          carry = carry.subarray(wait.window)
        }
        return pcm.length ? [[Number(pcm.some(Boolean)), pcm]] : []
      },
      async end(pcm: Buffer) { return !lines[pcm.at(-1)! - 1]?.unfinished },
      async transcribe(pcm: Buffer) {
        if (now) await later(wait.transcribe)
        const parts = [...new Set(pcm)].filter(Boolean).map(n => lines[n - 1]), text = parts.map(line => line.text).join(' ')
        said.set(text, parts)
        return { text, confidence: null }
      },
      close() {},
    }),
  })
  try {
    await session.receive({ type: 'joined', generation: 1 })
    for (; now < seconds * 1000; now += 20) {
      for (const [i, line] of lines.entries()) if (now >= line.at * 1000 && now < (line.at + line.length) * 1000)
        void session.receive({ type: 'frame', generation: 1, userId: line.guest ? snow(8) : owner, pcm16: Buffer.alloc(640, i + 1) })
      if (wait.window && lines.some(line => now === Math.round((line.at + line.length) * 1000)))
        void session.receive({ type: 'speechEnd', generation: 1, userId: owner })
      if (playing) {
        const { frame } = playing, text = texts[frame.pcm16.length ? frame.pcm16.readInt16LE() - 1 : -1], last = sounds.at(-1)
        const event = { generation: 1, userId: frame.userId }
        if (text && (last?.text !== text || last.done || last.to < now - 20)) sounds.push({ from: now, to: now, text, done: false })
        playing.sent = Math.min(frame.pcm16.length, playing.sent + 960)
        if (text) sounds.at(-1)!.to = now
        if (playing.sent) void session.receive({ type: 'playbackProgress', ...event, acceptedBytes: playing.sent })
        if (playing.sent === frame.pcm16.length) {
          playing = undefined
          if (frame.stream !== 'chunk') sounds.at(-1)!.done = true
          void session.receive({ type: 'playbackStopped', ...event, reason: 'finished' })
        }
      }
      mock.timers.tick(20)
      await setImmediate()
    }
    const timing = db.prepare("SELECT name FROM sqlite_master WHERE name='voice_answers'").get() ? db.prepare('SELECT * FROM voice_answers').all() : []
    const pauses = db.prepare("SELECT name FROM sqlite_master WHERE name='voice_pauses'").get() ? db.prepare('SELECT * FROM voice_pauses').all() : []
    return { sounds, posts, cancels, handoffs, decisions, requests, timing, pauses }
  } finally {
    await session.leave()
    mock.timers.reset()
  }
}

if (import.meta.main) {
  const rows = readFileSync(new URL('./talk.tsv', import.meta.url), 'utf8').trim().split('\n').map(row => row.split('\t'))
  const lines = rows.map(([id, at, length, kind, intent, text]) => ({ id, at: Number(at), length: Number(length), kind, text, intent,
    guest: kind === 'G', unfinished: kind === 'C', reply: kind === 'P' ? () => `${id} 답이야. ${id} ${'긴 이야기야 '.repeat(8)}끝이야.` : undefined }))
  const write = Number(process.argv[2] ?? 2500)
  const result = await talk(lines, 900, { write })
  const heard = (id: string, ending = '') => result.sounds.find(s => s.text.includes(id + ' ') && s.text.includes(ending) && (!ending || s.done))
  const asked = lines.filter(line => 'DRPI'.includes(line.kind)), replies = asked.map(line => heard(line.id)?.from)
  const late = asked.flatMap((line, i) => replies[i] === undefined ? [] : [replies[i]! / 1000 - line.at - line.length]).sort((a, b) => a - b)
  const resumed = lines.filter(line => 'FK'.includes(line.kind)).flatMap(line => {
    const start = Math.round(line.at * 1000), end = Math.round((line.at + line.length) * 1000)
    const cut = result.sounds.find(s => s.from <= start && !s.done && s.to >= start - 20 && s.to <= start + 20)
    return cut ? [[line.id, (result.sounds.find(s => s.from > start && s.text === cut.text)?.from ?? NaN) - end]] : []
  })
  const tasks = lines.filter(line => line.kind === 'T').map(line =>
    [line.id, result.sounds.find(s => s.from > (line.at + line.length) * 1000)?.text ?? null])
  console.log(JSON.stringify({ write, asked: asked.length, answered: late.length, unanswered: asked.filter((_, i) => replies[i] === undefined).map(l => l.id),
    unfinished: asked.filter(l => !['B01', 'B04', 'B10'].includes(l.id) && !heard(l.id, '끝이야')).map(l => l.id),
    answeredSideTalk: lines.filter(l => 'SGFKQ'.includes(l.kind) && heard(l.id)).map(l => l.id),
    resumedAfterMs: Object.fromEntries(resumed), tasks: Object.fromEntries(tasks),
    slow: Object.fromEntries(asked.flatMap((line, i) => replies[i]! / 1000 - line.at - line.length > 5 ? [[line.id, Math.round(replies[i]! / 10 - (line.at + line.length) * 100) / 100]] : [])),
    seconds: { median: late[late.length >> 1], p95: late[Math.ceil(late.length * 0.95) - 1], max: late.at(-1) },
    cancels: result.cancels.length, decisions: result.decisions.length, commands: result.handoffs.length,
    speechRequests: result.requests.length, busiestMinute: Math.max(...result.requests.map(t => result.requests.filter(x => x > t - 60_000 && x <= t).length)) }, null, 1))
}
