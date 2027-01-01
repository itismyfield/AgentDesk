import { test, type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import { chmodSync, mkdtempDisposableSync, readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { setImmediate } from 'node:timers/promises'
import { randomUUID } from 'node:crypto'
import { DatabaseSync } from 'node:sqlite'
import { openVoiceDb, prune, VoiceBudget } from '../src/budget.ts'
import { absent, written, unanswered, running } from '../src/fillers.ts'
import { prepareModels } from '../src/listen.ts'
import { connectVoice } from '../src/connect.ts'
import { roomChat } from '../src/chat.ts'
import phrases from '../config/phrases.ko.json' with { type: 'json' }
import { startAssistant } from '../src/main.ts'
import { clipSettings, modelConfig, speechVoice, ttsFrameBytes } from '../src/model_config.ts'
import { voiceTransport } from '../src/transport.ts'
import { lab, settings } from './assistant.ts'
import { talk } from './talk.ts'
import { namesOf, leftover, type Agent, type Job } from '../src/results.ts'

const snow = (n: number) => String((BigInt(Date.now() - 1420070400000 + 1000) << 22n) + BigInt(n))
const owner = snow(1), channel = snow(2), parent = snow(3), message = snow(4)
const helperChannel = snow(7), archiveChannel = snow(8)
const turn = (id: string) => `discord:${channel}:${id}`
const origin = (id: string) => `dlg:${turn(id)}#delivered`
const missingRecord = () => ({
  outcome: 'completed', status: 'partial', summary: null, confirmed_at: new Date().toISOString(),
  final_answer_text: null, final_answer_boundary: null, answer_absence_reason: 'record_missing',
})

type Task = { state: string; to?: string; name?: string; result?: string; unconfirmed?: boolean }

type Listed = { id: string; name: string; private: boolean }
async function room(t: TestContext, prepare?: (file: string) => void, projects: Listed[] = []) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  t.mock.method(AbortSignal, 'timeout', (ms: number) => {
    const limit = new AbortController()
    setTimeout(() => limit.abort(), ms).unref()
    return limit.signal
  })
  const dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  t.after(() => dir.remove())
  prepare?.(join(dir.path, 'voice.sqlite'))
  const posts: { bot: string; content: string; channel_id: string }[] = [], spoken: string[] = []
  const cancels: unknown[] = [], closed: string[] = [], classified: string[] = [], played: string[] = []
  const state = {
    recalls: [] as unknown[], anchors: undefined as object[] | undefined, recalled: Response.json({ source: 'memento', fragments: [] }),
    recallWait: Promise.resolve(), recallSignals: [] as (AbortSignal | null | undefined)[], replySignals: [] as AbortSignal[],
    taskName: '', nameWait: Promise.resolve(), naming: [] as unknown[], receiptDown: false, receiptWait: Promise.resolve(),
    allowed: true, effect: undefined as string | undefined, effectWait: Promise.resolve(), effectFailures: 0, effectAsked: [] as string[], effectConfidence: 1, stops: [] as string[], unstoppable: false, answer: 'research', confidence: 1, text: '', asr: 1 as number | null, ended: true, active: '', background: false,
    decision: {} as {
      ref: string; agent_id: string; target: { channel_id: string }; context: string; title: string; request_id: string
      forum_thread_id: string | null; record_only?: boolean; recipient?: string; options: { key: string; label: string }[]
    },
    bindings: [{ agentId: 'helper', channelId: helperChannel }, { agentId: 'archive', channelId: archiveChannel }],
    delivery: null as string | null, publicationDown: false,
    probabilities: {}, failedSend: '', pending: false, listing: Promise.resolve(), approvals: 0, watcherWait: Promise.resolve(),
    duringClassification: undefined as (() => void) | undefined,
    turns: {} as Record<string, string>, projects, items: [] as object[], boardDown: false, listDown: false, listWait: Promise.resolve(), looked: [] as string[], unknownFact: false, reply: '테스트 대답.', compose: undefined as ((tasks: Task[]) => string) | undefined, replyWait: Promise.resolve(), agents: [{ id: 'agent', name: '비서방' }, { id: 'helper', name: '오비서' }, { id: 'archive', name: '서고지기' }] as Agent[], route: '', routed: [] as string[], agentsDown: false, handoffs: [] as { to: string; origin_id: string; prompt: string; from_agent_id: string; requester_channel_id: string; requester_key?: string; routing_prompt?: string; turn_id: string; refused: boolean }[], handoffStatus: 200, workerRuns: false, foreground: false, lost: false, known: new Set<string>(), chatTtsFailure: false, answerStatus: 0, ttsStatus: 0, rejectTtsFor: '', rejection: Promise.resolve(), posting: Promise.resolve(), asked: [] as string[], contexts: [] as { request: string; tasks: Task[]; conversation: { role: string; text: string }[]; uncertain_intent?: string; memories?: { content: string; saved_at?: string }[] }[], instructions: [] as string[], decisionFailure: false, changeDuringClassification: '', classificationWait: Promise.resolve(), asrMs: 0, classifyMs: 0, scenes: [] as { recent: { role: string; text: string }[]; assistant_asked: boolean; agents: string[] }[], classificationSignals: [] as (AbortSignal | null | undefined)[], results: new Map<string, object>(), transcripts: [] as object[], failures: 0,
  }
  let key = '', playing: number | undefined
  async function api(path: string, init: RequestInit, before?: () => void) {
    before?.()
    const body = init.body && JSON.parse(String(init.body))
    const url = new URL(path, 'http://localhost')
    if (url.pathname === '/api/decision' && body.options.some(([key]: string[]) => key === 'pay')) {
      state.effectAsked.push(body.state.utterance)
      await state.effectWait
      if (state.effectFailures-- > 0) throw new Error()
      return Response.json({ answer: state.effect ?? (/지워|지우|삭제|결제/.test(body.state.utterance) ? 'delete' : 'none'), confidence: state.effectConfidence })
    }
    if (url.pathname === '/api/memory/recall') {
      state.recalls.push(body)
      state.recallSignals.push(init.signal)
      const result = state.recalled
      await Promise.race([state.recallWait, new Promise(resolve => init.signal?.addEventListener('abort', resolve, { once: true }))])
      init.signal?.throwIfAborted()
      return result
    }
    if (url.pathname === '/api/automations/control') {
      state.stops.push(body.id)
      return state.unstoppable ? new Response(null, { status: 404 }) : Response.json({ ok: true })
    }
    if (url.pathname === '/api/decision') {
      classified.push(body.state.utterance)
      state.scenes.push(body.state)
      state.classificationSignals.push(init.signal)
      const result = { answer: state.answer, confidence: state.confidence, probabilities: state.probabilities }
      if (state.answer === 'recall') Object.assign(result, { agent_id: 'archive', workspace: 'other', global: true })
      await state.classificationWait
      state.duringClassification?.()
      if (state.classifyMs) await new Promise<void>(resolve => setTimeout(resolve, state.classifyMs))
      if (state.decisionFailure) throw new Error()
      if (state.changeDuringClassification) state.active = state.changeDuringClassification
      return Response.json(result)
    }
    if (path === '/api/discord/send') {
      posts.push(body)
      await state.posting
      if (state.failedSend === body.bot) throw new Error()
      return Response.json({ ok: true, ...body, message_id: message })
    }
    if (path === '/api/discord/bindings') return Response.json({ bindings: state.bindings })
    if (path === '/api/decisions') {
      key = new Headers(init.headers).get('x-agentdesk-decision-owner')!
      assert.match(key, /^[a-f0-9]{64}$/)
      state.approvals++
      await state.posting
      const receipt = { ok: true, created: true, request_id: randomUUID(), publication: state.pending ? 'posting' : 'disabled', forum_id: snow(9),
        forum_thread_id: state.pending ? null : snow(5) }
      state.decision = { ...body, ...receipt }
      return Response.json(receipt)
    }
    if (path === '/api/decisions/' + state.decision.request_id) {
      assert.equal(new Headers(init.headers).get('x-agentdesk-decision-owner'), key)
      if (state.publicationDown) return new Response(null, { status: 503 })
      return Response.json({ ok: true, delivery: state.delivery, delivery_detail: state.delivery === 'closing' ? 'request_closed' : null,
        publication: state.pending ? 'posting' : 'disabled', forum_thread_id: state.pending ? null : snow(5) })
    }
    if (path.startsWith('/api/decisions/') && path.endsWith('/close')) {
      assert.equal(new Headers(init.headers).get('x-agentdesk-decision-owner'), key)
      closed.push(path)
      return Response.json({ ok: true })
    }
    if (path === `/api/channels/${channel}/watcher-state`) {
      if (!state.active) return new Response(null, { status: 404 })
      const active = state.active
      await state.watcherWait
      return new Response(`{"mailbox_active_user_msg_id":${active},"relay_health":{"channel_id":${channel},"active_turn":"${state.background ? 'explicit_background' : 'foreground'}"}}`)
    }
    const cancel = path.match(/^\/api\/turns\/(\d+)\/cancel$/)
    if (cancel) {
      cancels.push(cancel[1] === channel ? body : { thread: cancel[1], ...body })
      return new Response(null, { status: 409 })
    }
    if (url.pathname === '/api/agents/agent/transcripts' && url.searchParams.get('channel_id') === channel)
      return Response.json({ agent_id: 'agent', transcripts: state.transcripts })
    if (path === '/api/agents/agent/anchors') return state.anchors ? Response.json({ anchors: state.anchors }) : new Response(null, { status: 404 })
    if (/^\/api\/(?:agents\/[a-z]+\/turn|projects)/.test(path)) state.looked.push(path)
    const looking = path.match(/^\/api\/agents\/([a-z]+)\/turn$/)?.[1]
    if (looking) return state.turns[looking] ? Response.json({ agent_id: looking, status: state.turns[looking], current_tool_line: '비밀 경로' }) : new Response(null, { status: 503 })
    if (path === '/api/projects?limit=200' && state.listDown) return new Response(null, { status: 503 })
    if (path === '/api/projects?limit=200') {
      const { projects } = state
      await state.listWait
      return Response.json({ projects })
    }
    if (path === '/api/projects/moon' && state.boardDown) return new Response(null, { status: 503 })
    if (path.startsWith('/api/projects/')) return Response.json(path.endsWith('/status') ? { items: state.items } : { project: { board: [{ id: 'build', name: '구현' }] } })
    if (path === '/api/agents') await state.listing
    if (path === '/api/agents' && state.agentsDown) return new Response(null, { status: 503 })
    if (path === '/api/agents') return Response.json({ agents: state.agents })
    if (path.endsWith('/handoff')) {
      const selecting = body.select_only && body.prompt === undefined && body.origin_id === undefined
      if (!selecting) await state.posting
      init.signal?.throwIfAborted()
      const turn_id = `discord:${parent}:${snow(50 + state.handoffs.length)}`
      const key = body.requester_key, down = state.handoffStatus !== 200
      const refused = down || !state.foreground && state.workerRuns && !state.known.has(key)
      let to = path.split('/')[3]
      if (to === 'auto' && !refused) {
        state.routed.push(body.routing_prompt)
        if (['undecided', 'unlisted'].includes(state.route)) return Response.json({ ok: false, reason: state.route })
        const named = state.agents.filter(agent => namesOf(agent).some(name => new RegExp(name + '\\s*(?:한테|에게|께|더러|시켜|해달라고)').test(body.routing_prompt)))
        if (!state.route && named.length > 1) return Response.json({ ok: false, reason: 'unlisted' })
        to = state.route || (named[0]?.id ?? 'agent')
        if (selecting) return Response.json({ ok: true, to_agent_id: to })
      }
      if (!selecting) state.handoffs.push({ to, turn_id, refused, ...body })
      if (refused) return Response.json({ error: 'delegation_worker_cannot_delegate' }, { status: down ? state.handoffStatus : 403 })
      if (to === 'agent') state.workerRuns = true
      if (key && !state.foreground) state.known.add(key)
      if (state.lost) throw new Error('reply lost')
      return Response.json({ ok: true, to_agent_id: to, origin_id: body.origin_id, turn_id })
    }
    if (url.pathname.endsWith('/input-result')) {
      await state.receiptWait
      if (state.receiptDown) return new Response(null, { status: 503 })
      const result = state.results.get(url.searchParams.get('origin_id')!)
      return result ? Response.json(result) : new Response(null, { status: 404 })
    }
    throw new Error('unexpected path')
  }
  const db = openVoiceDb(dir.path)
  t.after(() => db.close())
  save(db, written, unanswered)
  const discord = lab(dir.path)
  const jobs: Job[] = []
  async function start(channelId = channel) {
    const callId = randomUUID()
    const chat = roomChat(db, discord.http, 'test', assert.fail).open(callId, settings.VOICE_CHANNEL_ID, 'bot', { id: '1', name: '수달' }, assert.fail)
    const session: ReturnType<typeof connectVoice> = connectVoice({ callId, ownerId: owner, generation: 1, channelId, roomId: settings.VOICE_CHANNEL_ID,
      parentId: parent, guildId: snow(6), agentId: 'agent', ownerVerified: true, externalConsent: true }, {
      api, config: modelConfig(), jobs, budget: new VoiceBudget(db), authorized: () => state.allowed,
      changed: chat.changed, failed() { state.failures++ },
      call: { leave() {}, stopPlayback() {
        if (playing !== undefined) { playing = undefined; void session.receive({ type: 'playbackStopped', generation: 1, userId: owner, reason: 'interrupted' }) }
      }, play(frame) { played.push(frame.pcm16.toString('utf16le')); playing = frame.pcm16.length; return true } },
      async *interaction(path, body, signal) {
        if (state.answerStatus) return yield* voiceTransport(async () => new Response(null, { status: state.answerStatus })).interaction(path, body, signal)
        const context = JSON.parse(body.input)
        if (!context.conversation) {
          state.naming.push(context)
          await state.nameWait
          yield { type: 'text', text: state.taskName }
          return yield { type: 'complete', usage: { total_input_tokens: 1, total_output_tokens: 1, total_tokens: 2 } }
        }
        state.contexts.push(context)
        state.instructions.push(body.system_instruction)
        state.replySignals.push(signal)
        state.asked.push(context.request)
        const reply = state.unknownFact && !context.memories ? '[기억 찾기]' : state.compose?.(context.tasks)
        await state.replyWait
        yield { type: 'text', text: reply ?? state.reply }
        yield { type: 'complete', usage: { total_input_tokens: 1, total_output_tokens: 1, total_tokens: 2 } }
      },
      async *speech(text) {
        if (state.ttsStatus) return yield { type: 'error', status: state.ttsStatus, rejected: true }
        spoken.push(text)
        if (text === state.rejectTtsFor) {
          await state.rejection
          return yield { type: 'error', status: 429, rejected: true }
        }
        if (state.chatTtsFailure) {
          yield { type: 'audio', pcm16: Buffer.alloc(ttsFrameBytes, 3) }
          return yield { type: 'error', status: 429, rejected: false }
        }
        yield { type: 'audio', pcm16: Buffer.from(text, 'utf16le') }
      },
      prepared: prepareModels({
        async detect(pcm: Buffer): Promise<[number, Buffer][]> { return [[1, pcm]] },
        async end() { return state.ended },
        async transcribe() {
          const result = { text: state.text, confidence: state.asr }
          if (state.asrMs) await new Promise<void>(resolve => setTimeout(resolve, state.asrMs))
          return result
        },
        close() {},
      }),
    })
    await session.receive({ type: 'joined', generation: 1 })
    await setImmediate()
    return session
  }
  let session = await start()
  return {
    db, state, posts, cancels, closed, heard: session.heard, classified, spoken, played, chat: discord.chat, commands: () => state.handoffs.filter(job => job.to === 'agent').map(job => ({ ...job, content: job.prompt })),
    async begin(text: string, userId = owner) {
      state.text = text
      await session.receive({ type: 'frame', userId, generation: 1, pcm16: Buffer.alloc(640, 12) })
    },
    async say(text: string, userId = owner, interrupt = false) {
      if (!interrupt) await this.drain()
      await this.begin(text, userId)
      t.mock.timers.tick(1000)
      await setImmediate()
    },
    async nameFirst(text: string, taskName: string) {
      const posted = Promise.withResolvers<void>()
      Object.assign(state, { taskName, posting: posted.promise })
      await this.say(text)
      posted.resolve()
      await setImmediate()
      await this.drain()
    },
    async drain() { while (playing !== undefined) { await this.progress(playing); await this.finishClip() } },
    async poll() { await session.poll(); await setImmediate() },
    async arrival() {
      await session.receive({ type: 'participant', generation: 1, userId: snow(10), present: true })
    },
    async progress(bytes: number) {
      await session.receive({ type: 'playbackProgress', generation: 1, userId: owner, acceptedBytes: bytes })
    },
    async finishClip() {
      playing = undefined
      await session.receive({ type: 'playbackStopped', generation: 1, userId: owner, reason: 'finished' })
    },
    async leave() { await session.receive({ type: 'left', generation: 1 }); await setImmediate() },
    async restart(channelId?: string) { session = await start(channelId) },
    settle(job: { to: string; origin_id: string; turn_id?: string }, text?: string | object, outcome = 'completed', thread = job.turn_id?.split(':')[1] ?? snow(40)) {
      const old = state.results.get(job.origin_id) as { channel_id?: string; turn_id?: string } | undefined
      const turn_id = old?.channel_id === thread && old.turn_id || job.turn_id || `discord:${thread}:${snow(41 + state.results.size)}`
      state.results.set(job.origin_id, { ok: true, contract: 'input-result-v1', origin_id: job.origin_id, agent_id: job.to, channel_id: thread,
        turn_id, consumption: 'consumed', terminal: text === undefined ? null : { outcome, status: 'success', final_answer_boundary: { turn_id },
          ...typeof text === 'string' ? { final_answer_text: text } : text } })
      return turn_id
    },
    result(id: string, text: string, outcome = 'completed', target = parent, status = 'success') {
      state.results.set(origin(id), { ok: true, contract: 'input-result-v1', origin_id: origin(id), agent_id: 'agent',
        channel_id: target, turn_id: turn(id), consumption: 'consumed', terminal: { outcome, status,
          final_answer_boundary: { turn_id: turn(id) }, final_answer_text: text, summary: text } })
    },
  }
}

function save(db: DatabaseSync, ...texts: string[]) {
  for (const text of texts) db.prepare('INSERT INTO voice_clips(text,settings,pcm) VALUES(?,?,?)').run(text, clipSettings, Buffer.from(text, 'utf16le'))
}
function seedPhrases(file: string) {
  using db = openVoiceDb(dirname(file))
  save(db, ...Object.values(phrases).flat())
}

test('voice_waiting_phrase_plays_once_only_after_four_silent_seconds_and_goes_round_its_whole_group', async t => {
  const f = await room(t, seedPhrases), all = Object.values(phrases).flat()
  await f.say('보고서 찾아줘')
  await f.say('날씨 찾아줘')
  f.settle(f.state.handoffs[0], '보고서는 두 개야.')
  await f.poll()
  await f.drain()
  const heard: string[] = []
  for (const [answer, count] of [['status', 14], ['think', 6], ['chat', 5]] as const) {
    const round: string[] = []
    for (let i = 0; i < count; i++) {
      const ready = Promise.withResolvers<void>()
      Object.assign(f.state, { answer, replyWait: ready.promise, posting: ready.promise })
      f.played.length = 0
      await f.say(answer === 'status' ? '보고서 검색 결과 자세히 말해 줘' : '다음 질문')
      t.mock.timers.tick(2999)
      await setImmediate()
      assert.deepEqual(f.played, [])
      t.mock.timers.tick(1)
      await f.drain()
      t.mock.timers.tick(20_000)
      await f.drain()
      assert.equal(f.played.length, 1)
      round.push(f.played[0])
      ready.resolve()
      await setImmediate()
      await f.drain()
    }
    assert.equal(new Set(round).size, count, answer)
    heard.push(...round)
  }
  assert.deepEqual(new Set(heard), new Set(all))
  Object.assign(f.state, { answer: 'stop', active: message, watcherWait: new Promise(() => {}) })
  f.played.length = 0
  await f.say('멈춰')
  t.mock.timers.tick(60_000)
  await f.drain()
  assert.deepEqual(f.played, [])
})

test('voice_unsure_stop_gets_no_waiting_phrase_even_after_a_restart', async t => {
  const f = await room(t, seedPhrases)
  for (const answer of ['stop', 'stop_speaking']) {
    const ready = Promise.withResolvers<void>()
    Object.assign(f.state, { answer, confidence: 0.4, reply: '무엇을 멈출까?', replyWait: ready.promise })
    f.played.length = 0
    await f.say('이제 그만해')
    t.mock.timers.tick(20_000)
    await setImmediate()
    ready.resolve()
    await setImmediate()
    assert.deepEqual(f.played, ['무엇을 멈출까?'], answer)
    await f.leave()
    await f.restart()
  }
})

test('voice_ready_answer_is_not_held_back_by_a_waiting_phrase', async t => {
  const f = await room(t, seedPhrases), ready = Promise.withResolvers<void>()
  await f.drain()
  Object.assign(f.state, { answer: 'chat', replyWait: ready.promise })
  await f.say('고양이 다리는 몇 개야?')
  t.mock.timers.tick(3000)
  await f.progress(4)
  ready.resolve()
  await setImmediate()
  assert.deepEqual(f.played.slice(-2), [phrases.neutral[0], f.state.reply])
})

test('voice_missing_asr_confidence_allows_owner_request', async t => {
  const f = await room(t)
  f.state.asr = null
  await f.say('보고서 찾아줘')
  assert.deepEqual(f.classified, ['보고서 찾아줘'])
  assert.equal(f.commands().length, 1)
})

test('voice_request_authority', async t => {
  const f = await room(t)
  await f.say('외부로 보내지 마', snow(8))
  assert.deepEqual(f.classified, [])
  f.state.asr = 0.5
  await f.say('반복')
  await f.say('반복')
  assert.equal(f.played.filter(text => /잘 못 들었어/.test(text)).length, 2)
  assert.deepEqual(f.classified, [])
  f.state.asr = 1
  f.state.confidence = 0.6
  await f.say('이거 조사해 줘')
  assert.equal(f.state.approvals, 0)
  f.state.confidence = 1
  f.state.answer = 'work'
  await f.say('초안을 지워 줘')
  assert.equal(f.state.approvals, 1)
  assert.doesNotMatch(String(f.state.decision.context), /반복|외부로 보내지 마|이거 조사해 줘/)
  f.state.allowed = false
  await f.say('조사')
  assert.equal(f.commands().length, 0)
  assert.deepEqual(f.closed, [])
})

test('voice_joining_and_a_later_arrival_say_nothing_aloud', async t => {
  const f = await room(t)
  await f.arrival()
  await f.drain()
  assert.deepEqual([f.played, f.spoken], [[], []])
  assert.match([...f.chat.values()].join(''), /^$|통화 기록/)
})

test('voice_grave_request_goes_to_a_decision_post_and_is_not_handed_over', async t => {
  for (const [effect, answer, text] of [['delete', 'work', '지난달 회의록 문서 삭제해'], ['pay', 'work', '장바구니에 담아 둔 키보드 결제해 줘'],
    ['send', 'research', '써 둔 답장 그대로 발송해 줘'], ['publish', 'work', '오비서한테 그 저장소 공개로 바꾸라고 해 줘']] as const) await t.test(effect, async child => {
    const f = await room(child)
    Object.assign(f.state, { effect, answer })
    await f.say(text)
    await f.drain()
    assert.deepEqual([f.state.approvals, f.state.handoffs, f.played], [1, [], ['응, 알겠어.', '이건 결정 글에 올려 뒀어.']])
    assert.ok(String(f.state.decision.context).endsWith(text))
    Object.assign(f.state, { effect: 'none', answer: 'work' })
    await f.say('회의록 초안을 고쳐 줘')
    assert.deepEqual([f.state.approvals, f.state.handoffs.length], [1, 1])
  })
})

test('voice_request_is_acknowledged_at_once_and_handed_over_once_after_a_slow_verdict', async t => {
  const f = await room(t), verdict = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'work', route: 'helper', effect: 'none', effectWait: verdict.promise })
  await f.say('회의록 초안을 고쳐 줘')
  await f.drain()
  assert.deepEqual([f.played, f.state.handoffs], [['응, 알겠어.'], []])
  f.state.answer = 'chat'
  await f.say('고양이 다리는 몇 개야?')
  await f.drain()
  t.mock.timers.tick(2000)
  await setImmediate()
  assert.equal(f.state.effectAsked.filter(text => text.includes('초안')).length, 2)
  t.mock.timers.tick(1000)
  await setImmediate()
  assert.deepEqual([f.played.at(-1), f.state.handoffs], [f.state.reply, []])
  verdict.resolve()
  await setImmediate()
  t.mock.timers.tick(20_000)
  await setImmediate()
  await f.drain()
  assert.deepEqual([f.played.at(-1), f.state.handoffs.map(job => job.to), f.state.approvals], ['오비서한테 회의록을 처리해 달라고 했어.', ['helper'], 0])
  assert.doesNotMatch(f.state.handoffs[0].prompt, /고양이/)
})

test('voice_request_without_a_verdict_is_handed_over_only_when_it_is_surely_an_inquiry', async t => {
  const never = new Promise<void>(() => {}), mixed = { answer: 'research', confidence: 0.4, probabilities: { research: 0.4, work: 0.35 } }
  for (const [name, setup, sent] of [['first ask fails', { answer: 'work', effectFailures: 1 }, 1], ['work fails twice', { answer: 'work', effectFailures: 2 }, 0],
    ['work gets no answer', { answer: 'work', effectWait: never }, 0], ['inquiry gets no answer', { answer: 'research', effectWait: never }, 1],
    ['unclear verdict', { answer: 'work', effect: 'delete', effectConfidence: 0.4 }, 1], ['unsure which', { ...mixed, effectFailures: 2 }, 0]] as const) await t.test(name, async child => {
    const f = await room(child)
    Object.assign(f.state, { route: 'helper' }, setup)
    await f.say('회의록 초안을 살펴 줘')
    if ('effectWait' in setup) {
      child.mock.timers.tick(9999)
      await setImmediate()
      assert.deepEqual([f.state.handoffs, f.state.approvals], [[], 0])
      child.mock.timers.tick(1)
      await setImmediate()
    }
    await f.drain()
    assert.deepEqual([f.state.handoffs.length, f.state.approvals], [sent, 1 - sent])
    assert.deepEqual(f.played, ['응, 알겠어.', sent ? '오비서한테 회의록을 ' + (setup.answer === 'research' ? '알아봐' : '처리해') + ' 달라고 했어.' : '이건 결정 글에 올려 뒀어.'])
  })
})

test('voice_cancel_reaches_a_request_that_still_waits_for_its_verdict', async t => {
  const f = await room(t), verdict = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'work', effectWait: verdict.promise })
  await f.say('회의록 초안을 고쳐 줘')
  f.state.answer = 'stop'
  await f.say('취소해')
  t.mock.timers.tick(3000)
  await setImmediate()
  assert.equal(f.state.effectAsked.filter(text => text.includes('초안')).length, 1)
  verdict.resolve()
  await setImmediate()
  for (let i = 0; i < 2; i++) { await f.poll(); await f.drain() }
  assert.deepEqual([f.state.handoffs, f.state.approvals, f.played], [[], 0, ['응, 알겠어.', '기다리던 일은 보내지 않고 닫았어.']])
})

test('voice_request_waiting_for_its_verdict_when_the_call_ends_is_settled_exactly_once', async t => {
  for (const [name, pending, setup, expected] of [['harmless', 'effectWait', { effect: 'none' }, [1, 0, 0]], ['one of the four', 'effectWait', { effect: 'delete' }, [0, 1, 0]],
    ['worker without a channel', 'effectWait', { effect: 'delete', bindings: [] }, [0, 0, 1]],
    ['nobody to hand it to', 'effectWait', { effect: 'none', agentsDown: true }, [0, 0, 1]], ['decision post still being written', 'posting', { effect: 'delete' }, [0, 1, 0]]] as const) await t.test(name, async child => {
    const f = await room(child), verdict = Promise.withResolvers<void>()
    Object.assign(f.state, { answer: 'work', route: 'helper', [pending]: verdict.promise }, setup)
    await f.say('회의록 초안을 손봐 줘')
    const left = f.leave()
    await setImmediate()
    assert.deepEqual(f.state.handoffs, [])
    verdict.resolve()
    await left
    const cards: string[] = []
    const read = async <T>(path: string) => (path === '/api/agents' ? { agents: f.state.agents } : null) as T
    for (let i = 0; i < 2; i++) await leftover(f.db, read, 'none', 'agent', async (_room, _ref, title, text) => { cards.push(title + text); return snow(71) }, { owner, channel })
    assert.deepEqual([f.state.handoffs.length, f.state.approvals, cards.length], expected)
    assert.deepEqual(f.closed, [])
    if (f.state.approvals) assert.equal(f.state.decision.target.channel_id, helperChannel)
    if (cards.length) assert.match(cards[0], /회의록 작업[^]*통화가 끝나서 보내지 않았어/)
  })
})

test('voice_chat_record_sets_the_speaker_the_reply_and_the_entrusted_work_apart', async t => {
  const f = await room(t), page = () => [...f.chat.values()].join('\n').split('\n').slice(1).filter(Boolean)
  for (const [text, reply] of [['네', '응, 듣고 있어.'], ['산책 준비물 뭐야?', '물이랑 모자야. 더 알려 줄까?'], ['응', '간식도 챙겨.']]) {
    Object.assign(f.state, { answer: 'chat', reply })
    await f.say(text)
    await f.drain()
  }
  assert.deepEqual(page(), ['> 응, 듣고 있어.', '**수달** 산책 준비물 뭐야?', '> 물이랑 모자야. 더 알려 줄까?', '**수달** 응', '> 간식도 챙겨.'])
  Object.assign(f.state, { answer: 'research', route: 'helper' })
  await f.nameFirst('회의록에서 결정된 것만 뽑아 줘', '회의 결정 요약')
  await f.nameFirst('느린 까닭 찾아 줘', '지연 조사')
  for (const [i, text] of ['두 가지야.', '캐시 탓이야.'].entries()) {
    f.settle(f.state.handoffs[i], text)
    await f.poll()
    await f.drain()
  }
  Object.assign(f.state, { answer: 'work', route: 'agent', taskName: '' })
  await f.say('예전 초안은 지워 줘')
  await f.drain()
  await f.say('목차를 고쳐 줘')
  await f.drain()
  f.settle(f.state.handoffs[2], '권한이 없어.', 'failed')
  await f.poll()
  await f.drain()
  assert.deepEqual(page().slice(5), ['**수달** 회의록에서 결정된 것만 뽑아 줘', '**오비서에게 맡김 · 회의 결정 요약**', '**수달** 느린 까닭 찾아 줘', '**오비서에게 맡김 · 지연 조사**',
    '**오비서 결과 · 회의 결정 요약** 두 가지야.', '**오비서 결과 · 지연 조사** 캐시 탓이야.',
    '**수달** 예전 초안은 지워 줘', '**결정 글에 올림**', '**수달** 목차를 고쳐 줘', '**비서가 직접 맡음 · 작업 4번**', '**비서 실패 · 작업 4번**'])
  assert.doesNotMatch([...f.chat.values()].join(''), /주인|90일|180일|\p{Extended_Pictographic}/u)
})

test('voice_note_request_is_claimed_only_when_an_agent_took_it', async t => {
  for (const status of [200, 422]) await t.test(String(status), async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'work', route: 'helper', handoffStatus: status })
    await f.say('내일 할 일로 우유 사기 적어 줘')
    await f.drain()
    assert.equal(f.state.handoffs.length, 1)
    assert.deepEqual(f.played, ['응, 알겠어.', status === 200 ? '오비서한테 그 일을 처리해 달라고 했어.' : '일을 시작하지 못했어. 아직 아무한테도 맡기지 않았어.'])
  })
})

test('voice_result_is_read_without_marks_and_says_whose_guess_it_is', async t => {
  for (const [answer, spoken] of [
    ['## **제 추정**은 `캐시` 탓이야. 제가 본 기록은 [세 건](https://example.com)이야.\n\n- 나머지 설명', '오비서의 추정은 캐시 탓이야. 오비서가 본 기록은 세 건이야.'],
    ['**2~3**건에 15~20초 걸려. ~~예전~~ 기록은 5 ~ 6초야.', '2에서 3건에 15에서 20초 걸려. 예전 기록은 5에서 6초야.'],
    ['2026-12-31에 02-000-0000으로 전화해.', '2026-12-31에 02-000-0000으로 전화해.']
  ] as const) await t.test(answer, async child => {
    const f = await room(child)
    await f.say('오비서한테 느린 까닭 찾아달라고 해 줘')
    await f.drain()
    f.settle(f.state.handoffs[0], answer)
    await f.poll()
    await f.drain()
    assert.equal(f.played.at(-1), '오비서가 그 일을 찾아봤어. ' + spoken)
  })
})

test('voice_approval_after_hangup_leaves_one_request_for_the_selected_worker', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'work', route: 'helper' })
  await f.say('회의록 초안을 삭제해 줘')
  const d = f.state.decision
  assert.match(d.title, /오비서에게 맡길까요\?/)
  assert.deepEqual([d.agent_id, d.target.channel_id, d.record_only, d.recipient], ['helper', helperChannel, undefined, undefined])
  assert.deepEqual(d.options.map(o => [o.key, o.label]), [['voice_approve', '승인'], ['voice_decline', '거절']])
  assert.ok(d.context.endsWith('회의록 초안을 삭제해 줘'))
  assert.equal(f.posts.filter(p => p.channel_id === channel && p.content.includes(d.forum_thread_id!)).length, 1)
  await f.leave()
  f.state.route = 'archive'
  await f.restart()
  await f.poll()
  assert.deepEqual([f.state.approvals, f.closed, f.state.handoffs], [1, [], []])
})

test('voice_approved_work_leaves_one_result_card_whether_started_before_or_after_hangup', async t => {
  for (const phase of ['running', 'waiting', 'stop during delivery']) await t.test(phase, async t => {
    const f = await room(t)
    f.state.answer = 'work'
    await f.say('오비서한테 초안을 지우라고 해 줘')
    const d = f.state.decision, job = { origin_id: 'decision:' + d.request_id, to: d.agent_id }
    if (phase === 'stop during delivery') {
      Object.assign(f.state, { answer: 'stop', delivery: 'may_have_sent' })
      await f.say('멈춰')
      assert.equal(f.closed.length, 1)
    } else if (phase === 'running') {
      f.settle(job, undefined, 'completed', d.target.channel_id)
      await f.poll()
      await f.drain()
    }
    await f.leave()
    const read = async <T>(path: string) => (path === '/api/agents' ? { agents: f.state.agents }
      : f.state.results.get(new URL(path, 'http://x').searchParams.get('origin_id')!) ?? null) as T
    const cards: string[] = []
    const check = () => leftover(f.db, read, 'none', 'agent', async (_room, _ref, title, text) => { cards.push(title + text); return snow(71) }, { owner, channel })
    assert.equal(await check(), 1)
    f.settle(job, '정리했어.', 'completed', d.target.channel_id)
    assert.deepEqual([await check(), await check(), cards.length], [0, 0, 1])
    assert.match(cards[0], /오비서[^]*정리했어/)
  })
})

test('voice_stop_reaches_running_work_while_another_decision_is_open', async t => {
  const f = await room(t)
  f.state.answer = 'work'
  await f.say('오비서한테 초안을 지우라고 해 줘')
  await f.drain()
  const d = f.state.decision
  f.state.answer = 'research'
  await f.say('서고지기한테 초안을 찾아 달라고 해 줘')
  await f.drain()
  const running = f.state.handoffs.at(-1)!
  assert.equal(running.to, 'archive')
  f.state.answer = 'stop'
  await f.say('멈춰')
  await f.drain()
  assert.deepEqual(f.closed, [`/api/decisions/${d.request_id}/close`])
  assert.deepEqual(f.state.stops, ['delegation:' + running.origin_id])
  assert.doesNotMatch(f.played.join(' '), /이미 시작한 일/)
})

test('voice_stop_during_delivery_keeps_listening_for_a_late_result', async t => {
  const f = await room(t)
  f.state.answer = 'work'
  await f.say('오비서한테 초안을 지우라고 해 줘')
  const d = f.state.decision
  Object.assign(f.state, { answer: 'stop', publicationDown: true })
  await f.say('멈춰')
  await f.drain()
  assert.match(f.played.at(-1)!, /결정 글을 닫았어/)
  f.settle({ origin_id: 'decision:' + d.request_id, to: d.agent_id }, '정리했어.', 'completed', helperChannel)
  await f.poll()
  await f.drain()
  assert.match(f.played.at(-1)!, /정리했어/)
})

test('voice_stop_reaches_an_approved_turn_when_a_new_decision_is_waiting', async t => {
  const f = await room(t)
  f.state.answer = 'work'
  await f.say('오비서한테 초안을 삭제하라고 해 줘')
  const d = f.state.decision
  const turn = f.settle({ origin_id: 'decision:' + d.request_id, to: d.agent_id }, undefined, 'completed', helperChannel)
  await f.poll()
  await f.say('두 번째 초안을 삭제해 줘')
  const next = f.state.decision
  assert.notEqual(next.request_id, d.request_id)
  f.state.answer = 'stop'
  await f.say('멈춰')
  assert.deepEqual(f.closed, [`/api/decisions/${next.request_id}/close`])
  assert.deepEqual(f.cancels, [{ thread: helperChannel, expected_message_id: turn.split(':')[2] }])
  assert.deepEqual(f.state.stops, [])
})

test('voice_stop_closes_a_queued_decision_and_targets_only_its_turn_if_already_running', async t => {
  for (const phase of ['queued', 'before first poll', 'same turn']) await t.test(phase, async t => {
    const f = await room(t)
    f.state.answer = 'work'
    const same = phase === 'same turn'
    await f.say(same ? '초안을 삭제해 줘' : '오비서한테 초안을 지우라고 해 줘')
    await f.drain()
    const d = f.state.decision, origin_id = 'decision:' + d.request_id
    const expected: unknown[] = []
    let active = message
    if (phase === 'queued') {
      f.state.delivery = 'closing'
      f.state.results.set(origin_id, { ok: true, contract: 'input-result-v1', origin_id, agent_id: d.agent_id,
        channel_id: d.target.channel_id, consumption: 'accepted' })
      await f.poll()
    } else {
      const id = f.settle({ origin_id, to: d.agent_id }, undefined, 'completed', d.target.channel_id).split(':')[2]
      if (same) active = id
      else expected.push({ thread: helperChannel, expected_message_id: id })
    }
    expected.push({ expected_message_id: active })
    Object.assign(f.state, { answer: 'stop', active })
    await f.say('멈춰')
    await f.drain()
    assert.deepEqual(f.closed, [`/api/decisions/${d.request_id}/close`])
    assert.deepEqual(f.state.stops, [])
    assert.deepEqual(new Set(f.cancels), new Set(expected))
    assert.doesNotMatch(f.played.at(-1)!, /보내지 않고/)
  })
})

test('voice_deferred_publication_announces_the_delay_and_links_the_post_once', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'work', pending: true })
  await f.say('초안을 삭제해 줘')
  await f.drain()
  assert.match(f.played.at(-1)!, /결정 글.*중/)
  await f.poll()
  await f.leave()
  await f.restart()
  Object.assign(f.state, { pending: false, publicationDown: true })
  await f.poll()
  assert.equal(f.posts.filter(p => p.content.endsWith('/' + snow(5))).length, 0)
  f.state.publicationDown = false
  await f.poll()
  await f.poll()
  await f.drain()
  assert.equal(f.played.filter(text => text.includes('결정 글에 올려 뒀어')).length, 1)
  assert.equal(f.posts.filter(p => p.content.endsWith('/' + snow(5))).length, 1)
  assert.deepEqual([f.state.approvals, f.state.handoffs], [1, []])
})

test('voice_self_approval_in_a_thread_announces_and_stops_only_the_thread_turn', async t => {
  const f = await room(t)
  f.state.answer = 'work'
  await f.say('초안을 삭제해 줘')
  await f.drain()
  const d = f.state.decision, job = { origin_id: 'decision:' + d.request_id, to: d.agent_id }
  assert.deepEqual([d.agent_id, d.target.channel_id], ['agent', channel])
  f.settle(job, undefined, 'completed', parent)
  await f.poll()
  const id = f.settle(job, undefined, 'completed', channel).split(':')[2]
  await f.poll()
  await f.drain()
  assert.deepEqual(f.played.filter(text => text.includes('시작했어')), ['내가 그 일을 처리하기 시작했어.'])
  f.state.answer = 'stop'
  await f.say('멈춰')
  assert.deepEqual(f.cancels, [{ expected_message_id: id }])
  assert.deepEqual([f.closed, f.state.stops], [[], []])
})

test('voice_approval_during_the_call_announces_the_worker_once_without_a_second_send', async t => {
  const f = await room(t)
  f.state.answer = 'work'
  await f.say('오비서한테 초안을 지우라고 해 줘')
  await f.drain()
  const d = f.state.decision
  const origin_id = 'decision:' + d.request_id
  f.state.results.set(origin_id, { ok: true, contract: 'input-result-v1', origin_id, agent_id: d.agent_id,
    channel_id: d.target.channel_id, consumption: 'retained' })
  await f.poll()
  await f.drain()
  assert.match(f.played.at(-1)!, /오비서가 그 일을 처리해 달라는 부탁을 받았어.*앞 일이 끝나기를 기다리고 있어/)
  assert.ok(!f.played.some(text => text.includes('시작했어')))
  const job = { origin_id, to: d.agent_id }
  f.settle(job, undefined, 'completed', d.target.channel_id)
  await Promise.all([f.poll(), f.poll()])
  await f.drain()
  await f.poll()
  f.settle(job, '정리했어.', 'completed', d.target.channel_id)
  await f.poll()
  await f.drain()
  assert.deepEqual(f.played.filter(text => text.includes('시작했어')), ['오비서가 그 일을 처리하기 시작했어.'])
  assert.match(f.played.at(-1)!, /정리했어/)
  assert.deepEqual([f.state.approvals, f.state.handoffs], [1, []])
})

test('voice_request_delivery and voice_departure_keeps_text', async t => {
  const f = await room(t)
  await f.say('보고서 찾아줘')
  assert.equal(f.commands().length, 1)
  assert.deepEqual([f.commands()[0].from_agent_id, f.commands()[0].requester_channel_id, f.posts], ['agent', channel, []])
  assert.match(f.commands()[0].content, /^음성에서 온 요청이라 잘못 들었을 수 있다\. 삭제, 결제, 외부 발송, 공개에 드는 일이 나오면 그 앞에서 멈추고 결정 글로 묻는다\. 번호를 잘못 들었을 수 있다\. 그 번호가 실제로 있고 말의 내용과 맞는지 먼저 보고, 맞지 않으면 바꾸는 일은 하지 말고 답에 적는다\. .*첫 문단은 소리 내어 읽을 두 문장.*보고서 찾아줘$/s)
  await f.drain()
  f.settle(f.commands()[0], '조회 완료.')
  await f.poll()
  await f.poll()
  await f.drain()
  assert.equal(f.spoken.filter(x => x.includes('조회 완료.')).length, 1)
  assert.equal(f.played.filter(x => x.includes('조회 완료.')).length, 1)
  const last = snow(14)
  f.state.active = last
  await f.poll()
  await f.leave()
  f.result(last, '퇴장 뒤 완료.')
  const count = f.played.length
  await f.say('다른 작업')
  await f.poll()
  assert.equal(f.played.length, count)
  assert.ok(!f.spoken.includes('퇴장 뒤 완료.'))
  assert.equal(f.commands().length, 1)
  assert.deepEqual(f.cancels, [])
})

test('voice_terminal_projection', async t => {
  const f = await room(t)
  const providers = ['claude', 'codex', 'antigravity']
  f.state.transcripts = [...providers, 'failed', 'foreign', 'running', 'child', 'partial'].map((provider, n) => {
    const id = snow(20 + n)
    if (provider === 'partial') f.result(id, '초안만 있어.', 'completed', parent, 'partial')
    else f.result(id, provider + ' 끝.', n === 3 ? 'failed' : 'completed', n === 4 ? snow(9) : parent)
    if (n === 5) f.state.results.set(origin(id), { terminal: null })
    return { turn_id: turn(id), channel_id: channel, provider, assistant_message: '중간', events: ['도구'], dispatch_id: n === 6 ? 'task' : null }
  })
  await f.poll()
  await f.poll()
  assert.deepEqual(f.spoken.filter(x => x.endsWith('끝.')).sort(), providers.map(p => p + ' 끝.').sort())
  assert.deepEqual(f.spoken.filter(x => x.includes('초안')), ['일부 완료됐어. 초안만 있어.'])
  assert.ok(!f.spoken.some(x => /중간|도구/.test(x)))
})

test('voice_no_reply_is_silent_only_for_anonymous_text_turns', async t => {
  const f = await room(t)
  await f.nameFirst('오비서한테 보고서 찾아달라고 해 줘', '보고서 검색')
  const before = f.played.length
  const noReply = { ...missingRecord(), answer_absence_reason: 'no_reply' }
  f.state.active = message
  f.settle({ to: 'agent', origin_id: origin(message) }, noReply, 'completed', parent)
  f.settle(f.state.handoffs[0], noReply)
  await f.poll()
  await f.drain()
  assert.deepEqual(f.played.slice(before), ['오비서가 보고서를 일부만 찾아봤어. 확인된 답은 없어.'])
})

test('voice_stop_is_fenced', async t => {
  const f = await room(t)
  f.state.answer = 'stop'
  f.state.active = message
  f.state.background = true
  await f.say('멈춰')
  assert.deepEqual(f.cancels, [])
  f.state.background = false
  f.state.changeDuringClassification = snow(8)
  await f.say('멈춰')
  await f.poll()
  assert.deepEqual(f.cancels, [{ expected_message_id: message }])
  Object.assign(f.state, { answer: 'research', active: '', changeDuringClassification: '' })
  await f.say('보고서 찾아줘')
  const [, thread, id] = f.commands()[0].turn_id.split(':')
  f.state.answer = 'stop'
  await f.say('멈춰')
  assert.deepEqual(f.cancels.slice(1), [{ thread, expected_message_id: id }])
  Object.assign(f.state, { answer: 'research', handoffStatus: 503 })
  await f.say('날씨 찾아줘')
  f.state.answer = 'stop'
  await f.say('멈춰')
  assert.deepEqual([f.cancels.length, f.state.stops], [2, ['delegation:' + f.state.handoffs[1].origin_id]])
})

test('voice_risky_word_keeps_classified_intent', async t => {
  const f = await room(t)
  f.state.answer = 'stop'
  f.state.active = message
  await f.say('배포 멈춰')
  assert.deepEqual(f.cancels, [{ expected_message_id: message }])
  f.state.answer = 'status'
  f.state.confidence = 0.99
  await f.say('배포 상태 알려줘')
  assert.equal(f.played.at(-1), '지금 작업이 돌고 있어.')
  assert.deepEqual(f.posts, [])
  assert.equal(f.state.approvals, 0)
  assert.equal(f.cancels.length, 1)
  f.state.answer = 'research'
  await f.say('어제 배포가 왜 실패했는지 조사해줘')
  assert.equal(f.commands().length, 1)
  assert.equal(f.state.approvals, 0)
})

test('voice_answer_waits_for_record', async t => {
  const f = await room(t)
  const id = snow(30)
  f.state.active = id
  f.result(id, '늦은 답.')
  const done = f.state.results.get(origin(id))!
  f.state.results.set(origin(id), { ...done, terminal: missingRecord() })
  await f.poll()
  t.mock.timers.tick(118_999)
  await setImmediate()
  await f.poll()
  assert.deepEqual(f.spoken, [])
  Object.assign(f.state, { active: '', answer: 'status' })
  await f.say('답이 왔어?')
  await f.drain()
  assert.deepEqual(f.spoken, ['끝났는데 답을 아직 못 받았어.'])
  f.state.results.set(origin(id), done)
  await f.poll()
  await f.poll()
  assert.deepEqual(f.spoken.slice(1), ['늦은 답.'])
})

test('voice_partial_waits_for_the_record_then_answers_status_without_claiming_success', async t => {
  const f = await room(t)
  await f.nameFirst('오비서한테 보고서 찾아달라고 해 줘', '보고서 검색')
  const [job] = f.state.handoffs
  f.settle(job)
  await f.poll()
  const start = f.played.length
  f.settle(job, missingRecord())
  await f.poll()
  Object.assign(f.state, { answer: 'status', compose: (tasks: Task[]) => tasks[0].result ?? '몰라.' })
  await f.say('답이 왔어?')
  await f.drain()
  t.mock.timers.tick(117_999)
  await setImmediate()
  f.state.answerStatus = 503
  await f.say('보고서 검색은 어떻게 됐어?')
  await f.drain()
  await f.poll()
  const waiting = f.played.slice(start)
  t.mock.timers.tick(1)
  await f.poll()
  await f.drain()
  await f.poll()
  const announcement = f.played.slice(start + waiting.length)
  await f.say('다시 알려 줘')
  await f.drain()
  const partial = '오비서가 보고서를 일부만 찾아봤어. 확인된 답은 없어.'
  const pending = '오비서가 보고서를 찾아봤는데 답을 아직 못 받았어.'
  const repeated = f.played.slice(start + waiting.length + announcement.length)
  assert.deepEqual({ waiting, announcement, repeated }, {
    waiting: [pending, pending],
    announcement: [partial], repeated: [partial],
  })
})

test('voice_partial_reads_only_the_same_turn_summary_and_keeps_it_for_followup', async t => {
  const f = await room(t)
  await f.nameFirst('오비서한테 문서 찾아달라고 해 줘', '문서 검색')
  const summary = '한 건 찾았어. 나머지는 미확인이야.'
  f.settle(f.state.handoffs[0], { status: 'partial', summary: summary + ' 세 번째 문장.', final_answer_text: '긴 본문.' })
  f.state.answer = 'status'
  await f.say('어디까지 됐어?')
  await f.drain()
  await f.poll()
  assert.equal(f.played.at(-1), '오비서가 문서를 일부만 찾아봤어. ' + summary)
  const log = [...f.chat.values()].join('')
  assert.ok(log.includes('**오비서 일부 완료 · 문서 검색** ' + summary))
  assert.equal(log.match(/일부 완료/g)?.length, 1)
  f.state.answer = 'chat'
  f.state.compose = tasks => tasks[0].result ?? '몰라.'
  const before = f.played.length
  await f.say('아까 답을 다시 읽어 줘')
  await f.drain()
  assert.match(f.played.slice(before).join(' '), /일부만 찾아봤어.*한 건 찾았어/)
  Object.assign(f.state, { answer: 'research', taskName: '' })
  await f.say('자료 비교해 줘')
  await f.drain()
  f.settle(f.commands()[0], { status: 'partial', summary: '다른 요약.', final_answer_text: '다른 본문.', final_answer_boundary: { turn_id: 'other' } })
  await f.poll()
  await f.drain()
  assert.equal(f.played.at(-1), '내가 그 일을 일부만 비교했어. 확인된 답은 없어.')
  assert.doesNotMatch(JSON.stringify([...f.chat.values()]), /다른 요약|다른 본문/)
})

test('voice_lost_auto_receipt_recovers_the_assigned_worker_without_resending', async t => {
  const f = await room(t)
  Object.assign(f.state, { route: 'helper', lost: true })
  await f.say('지난주 회의록을 찾아 줘')
  await f.drain()
  const job = f.state.handoffs[0]
  f.settle(job, '회의록은 두 개야.')
  const confirmed = f.state.results.get(job.origin_id)!
  f.state.results.set(job.origin_id, { ...confirmed, origin_id: '다른 요청' })
  await f.poll()
  await f.drain()
  assert.ok(!f.played.some(text => /달라고 했어|회의록은 두 개야/.test(text)))
  f.state.results.set(job.origin_id, confirmed)
  await f.poll()
  await f.poll()
  await f.drain()
  assert.equal(f.state.handoffs.length, 1)
  assert.equal(f.played.filter(text => text === '오비서한테 회의록을 찾아봐 달라고 했어.').length, 1)
  assert.equal(f.played.filter(text => text.includes('오비서') && text.includes('회의록은 두 개야.')).length, 1)
})

test('voice_uncertain_send_never_replays', async t => {
  const f = await room(t)
  f.state.handoffStatus = 503
  await f.say('자료 찾아줘')
  await f.restart()
  await f.poll()
  assert.equal(f.state.handoffs.length, 1)
  assert.ok(f.posts.some(p => p.bot === 'notify' && p.content.includes('보냈는지')))
  assert.ok(!f.spoken.includes('찾아볼게.'))
})

test('voice_transcript_expires', async t => {
  const f = await room(t)
  await f.say('보고서 확인해 줘', owner, true)
  await f.leave()
  const read = (table: string) => f.db.prepare('SELECT * FROM ' + table).all()
  const expiry = Date.now() + 30 * 86_400_000
  t.mock.timers.setTime(expiry - 1000)
  assert.deepEqual(read('recent_voice_log').map(r => r.transcript), ['보고서 확인해 줘'])
  assert.equal(read('recent_voice_requests').length, 1)
  t.mock.timers.setTime(expiry)
  for (const table of ['voice_log', 'voice_requests']) {
    assert.equal(read('recent_' + table).length, 0)
    assert.equal(read(table).length, 1)
  }
  prune(f.db)
  assert.equal(read('voice_log').length + read('voice_requests').length, 0)
  assert.ok(read('voice_usage').length > 0)
})

test('voice_interrupted_reply_keeps_the_started_sentence_on_departure', async t => {
  const f = await room(t)
  f.state.answer = 'status'
  f.state.active = message
  await f.say('상태 알려줘')
  const complete = f.played.at(-1)!
  await f.progress(Buffer.byteLength(complete, 'utf16le'))
  await f.finishClip()
  f.state.active = ''
  await f.say('다시 알려줘')
  assert.equal(f.played.at(-1), '지금 확인된 작업은 없어.')
  await f.progress(2)
  await f.leave()
  const log = f.db.prepare("SELECT transcript FROM recent_voice_log WHERE speaker='assistant'")
  assert.deepEqual(log.all().map(r => r.transcript), ['지금 작업이 돌고 있어.', '지금 확인된 작업은 없어. (말하다가 끊김)'])
})

test('voice conversational synthesis failure is counted once without replay or incomplete text history', async t => {
  const f = await room(t)
  f.state.answer = 'chat'
  f.state.chatTtsFailure = true
  const before = f.state.failures
  await f.say('간단한 대화')
  assert.equal(f.state.failures, before + 1)
  assert.equal(f.spoken.filter(x => x === '테스트 대답.').length, 1)
  await f.progress(ttsFrameBytes)
  await f.finishClip()
  assert.equal(f.db.prepare("SELECT count(*) AS count FROM voice_log WHERE speaker='assistant' AND transcript='테스트 대답.'").get()!.count, 0)
  await f.poll()
  assert.equal(f.spoken.filter(x => x === '테스트 대답.').length, 1)
  assert.deepEqual(f.posts.map(x => x.content), ['테스트 대답.'])
  assert.deepEqual({ ...f.db.prepare('SELECT requests, rejected FROM voice_answers').get() }, { requests: 1, rejected: 0 })
})

test('voice_uncertain_intent_is_always_answered_aloud_and_never_posted', async t => {
  const f = await room(t)
  f.state.reply = '무엇을 원하는지 알려 줘.'
  const hear = async (text: string, reply = /무엇을 원하는지/) => {
    const before = f.played.length
    await f.say(text)
    assert.equal(f.played.length, before + 1)
    assert.match(f.played.at(-1)!, reply)
  }
  f.state.active = message
  f.state.answer = 'work'
  f.state.confidence = 0.6
  await hear('그거 합쳐 줘')
  assert.equal(f.state.contexts.at(-1)!.uncertain_intent, 'work')
  f.state.answer = 'not_for_me'
  await hear('이전 말 이어서')
  assert.ok(f.state.contexts.at(-1)!.conversation.some(s => s.role === 'user' && s.text === '그거 합쳐 줘'))
  f.state.confidence = 0.99
  await f.say('다른 사람에게 하는 말')
  assert.equal(f.state.contexts.length, 2)
  f.state.confidence = 0.6
  f.state.answer = 'status'
  await hear('내 목소리 들려?')
  f.state.confidence = 0.7
  await hear('배포 상태 알려줘', /돌고 있어/)
  f.state.reply = '무엇을 원하는지 알려 줘.'
  f.state.confidence = 0.6
  for (const answer of ['work', 'research', 'stop', 'approval']) {
    f.state.answer = answer
    await hear('그거 합쳐 줘')
    assert.equal(f.state.contexts.at(-1)!.uncertain_intent, answer)
  }
  f.state.confidence = 1
  f.state.decisionFailure = true
  await hear('보고서 찾아줘')
  assert.equal(f.state.contexts.at(-1)!.uncertain_intent, undefined)
  assert.equal(f.state.approvals, 0)
  assert.deepEqual(f.posts, [])
  assert.deepEqual(f.cancels, [])
  f.state.decisionFailure = false
  f.state.answer = 'work'
  f.state.confidence = 0.95
  await f.say('합쳐 줘')
  assert.deepEqual([f.state.approvals, f.commands().length], [0, 1])
})

test('voice_uncertain_stop_still_silences_the_reply', async t => {
  for (const setup of [{ answer: 'stop', confidence: 0.7 }, { decisionFailure: true }, { asr: 0.5 }]) await t.test(JSON.stringify(setup), async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'chat', reply: '첫 문장이야. 둘째 문장이야. 셋째 문장이야.' })
    await f.say('이야기해 줘')
    assert.equal(f.played.at(-1), '첫 문장이야. ')
    Object.assign(f.state, { reply: '무엇을 멈출까?', active: message }, setup)
    f.result(message, '조회 완료.')
    await f.progress(2)
    await f.poll()
    await f.say('멈춰', owner, true)
    assert.match(f.played.at(-1)!, /무엇을 멈출까|잘 못 들었어/)
    await f.drain()
    assert.ok(f.spoken.includes('조회 완료.'))
    assert.ok(!f.played.some(text => /둘째 문장|조회 완료/.test(text)))
    assert.deepEqual([f.cancels, f.posts], [[], []])
    const lines = f.db.prepare("SELECT transcript FROM voice_log WHERE speaker='assistant' AND transcript LIKE '%문장이야%'").all()
    assert.deepEqual(lines.map(l => l.transcript), ['첫 문장이야. (말하다가 끊김)'])
  })
})

test('voice_stop_before_the_first_sound_does_not_ask_the_dropped_question_again', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', rejectTtsFor: f.state.reply, rejection: new Promise(() => {}) })
  await f.say('첫 질문')
  f.state.decisionFailure = true
  await f.say('멈춰', owner, true)
  assert.deepEqual(f.state.asked, ['첫 질문', '멈춰'])
  assert.equal(f.state.contexts[1].conversation.at(-1)?.text, '첫 질문')
})

test('voice_uncertain_work_stays_in_voice_on_failure', async t => {
  const reply = '초안 파일을 삭제할까?'
  for (const broken of [{ rejectTtsFor: reply }, { answerStatus: 503 }]) await t.test(JSON.stringify(broken), async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'work', confidence: 0.6, reply }, broken)
    await f.say('초안 파일을 지워 줘')
    assert.deepEqual([f.posts, f.state.approvals, f.cancels, f.played.at(-1)], [[], 0, [], '지금은 답을 못 했어.'])
  })
})

test('voice_rejected_synthesis_leaves_the_whole_answer_in_the_room_once_and_is_never_requested_again', async t => {
  const first = '첫 문장이야. ', rest = '둘째 문장이야. 셋째 문장이야.', reply = first + rest, running = '지금 작업이 돌고 있어.'
  const noted = '지금은 소리로 읽을 수 없어서 글로 남겼어.', unanswered = '지금은 답을 못 했어.'
  for (const [name, setup, requested, heard, posted] of [
    ['the first piece', { rejectTtsFor: first }, [first], [noted], [reply]],
    ['the later piece', { rejectTtsFor: rest }, [first, rest], [first, noted], [reply]],
    ['the later piece and the note', { rejectTtsFor: rest, failedSend: 'notify' }, [first, rest], [first, unanswered], [reply]],
    ['a status reply', { rejectTtsFor: running, answer: 'status', active: message }, [running], [noted], [running]],
  ] as const) await t.test(name, async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'chat', reply }, setup)
    const before = f.spoken.length
    await f.drain()
    f.played.length = 0
    await f.say('새 질문')
    f.state.active = ''
    for (let i = 0; i < 2; i++) { child.mock.timers.tick(1000); await setImmediate() }
    await f.drain()
    assert.deepEqual(f.spoken.slice(before), requested)
    assert.deepEqual(f.played, heard)
    assert.deepEqual(f.posts, posted.map(content => ({ bot: 'notify', channel_id: channel, content })))
    const answers = f.db.prepare('SELECT requests, rejected, audio FROM voice_answers WHERE audio IS NOT NULL').all().map(row => ({ ...row }))
    assert.deepEqual(answers, setup.rejectTtsFor === running ? [{ requests: null, rejected: null, audio: 'rate-limit' }] : [{ requests: requested.length, rejected: 1, audio: 'rate-limit' }])
    assert.equal(f.db.prepare('SELECT sum(micros) AS cost FROM voice_usage WHERE limited=1').get()!.cost, 0)
  })
})

test('voice_rejected_result_that_is_already_in_the_room_is_not_posted_again', async t => {
  const f = await room(t)
  await f.say('보고서 찾아줘')
  const before = f.posts.length
  f.state.rejectTtsFor = '내가 보고서를 찾아봤어. 조회 완료.'
  f.settle(f.commands()[0], '조회 완료.')
  for (let i = 0; i < 2; i++) { await f.poll(); t.mock.timers.tick(1000); await setImmediate() }
  assert.equal(f.spoken.filter(x => x === f.state.rejectTtsFor).length, 1)
  assert.equal(f.posts.length, before)
})

test('voice_stop_speaking_pauses_progress_until_the_next_owner_request', async t => {
  const f = await room(t), before = f.played.length
  const afterInterval = async () => { t.mock.timers.tick(30_000); await f.poll() }
  Object.assign(f.state, { active: message, answer: 'stop_speaking' })
  await f.say('그만 읽어. 일은 건드리지 마.')
  await afterInterval()
  assert.deepEqual(f.played.slice(before), [])
  f.state.answer = 'side_talk'
  await f.say('민수야, 어디 가?')
  await f.say('응.')
  f.state.answer = 'chat'
  await f.say('내 말 들려?', snow(8))
  f.result(message, '조회 완료.')
  f.state.active = snow(9)
  await afterInterval()
  assert.deepEqual(f.played.slice(before), ['조회 완료.'])
  await f.say('오늘 뭐 먹을까?')
  await f.drain()
  await afterInterval()
  assert.deepEqual(f.played.slice(before), ['조회 완료.', f.state.reply, '지금 작업이 돌고 있어.'])
})

test('voice_rejected_progress_notice_is_not_posted', async t => {
  const f = await room(t)
  Object.assign(f.state, { active: message, rejectTtsFor: '지금 작업이 돌고 있어.' })
  await f.drain()
  await f.poll()
  for (let i = 0; i < 2; i++) { t.mock.timers.tick(31_000); await f.poll() }
  assert.equal(f.spoken.filter(x => x === f.state.rejectTtsFor).length, 2)
  assert.deepEqual(f.posts, [])
})

test('voice_question_during_the_note_does_not_ask_the_written_answer_again', async t => {
  const f = await room(t), posting = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'chat', rejectTtsFor: f.state.reply, posting: posting.promise })
  await f.say('첫 질문')
  f.state.reply = '둘째 답.'
  await f.say('둘째 질문')
  posting.resolve()
  await setImmediate()
  assert.deepEqual(f.state.asked, ['첫 질문', '둘째 질문'])
  assert.deepEqual(f.posts.map(x => x.content), ['테스트 대답.'])
})

test('voice_state_written_by_the_previous_version_still_opens_a_call', async t => {
  const f = await room(t, file => {
    using old = new DatabaseSync(file)
    old.exec(`CREATE TABLE voice_timing(ref TEXT PRIMARY KEY, first_text_ms REAL, first_clip_ms REAL, created INTEGER) STRICT;
      CREATE TABLE voice_clips(text TEXT PRIMARY KEY, settings TEXT, pcm BLOB) STRICT;
      INSERT INTO voice_clips VALUES('이전 안내','old',X'0102')`)
    chmodSync(file, 0o600)
  })
  f.state.answer = 'chat'
  await f.say('안녕')
  assert.equal(f.db.prepare('SELECT requests FROM voice_answers').get()?.requests, 1)
  assert.equal(f.db.prepare("SELECT 1 FROM voice_clips WHERE settings='old'").get(), undefined)
})

test('voice_answer_is_read_in_one_piece_when_short_and_in_two_when_long', async t => {
  const f = await room(t)
  f.state.answer = 'chat'
  for (const [reply, pieces] of [['하나야. 둘이야.', ['하나야. 둘이야.']], ['하나야. 둘이야. 셋이야.', ['하나야. ', '둘이야. 셋이야.']]] as const) {
    const before = f.spoken.length
    f.state.reply = reply
    await f.say('이야기해 줘')
    assert.deepEqual(f.spoken.slice(before), pieces)
  }
})

test('voice_failed_turn_is_told_aloud_and_claims_a_note_only_after_it_is_sent', async t => {
  const reply = '테스트 대답.', noted = '지금은 소리로 읽을 수 없어서 글로 남겼어.', unanswered = '지금은 답을 못 했어.'
  for (const [name, broken, heard, posted] of [
    ['answer model fails', { answerStatus: 503 }, unanswered, unanswered],
    ['synthesis is rejected', { ttsStatus: 429 }, noted, reply],
    ['synthesis server fails', { ttsStatus: 502 }, noted, reply],
    ['the note is not sent either', { ttsStatus: 502, failedSend: 'notify' }, unanswered, reply],
  ] as const) await t.test(name, async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'chat' }, broken)
    f.played.length = 0
    await f.say('안녕')
    assert.deepEqual(f.played, [heard])
    assert.deepEqual(f.posts.map(x => x.content), [posted])
  })
})

test('voice rejection that arrives after departure posts nothing', async t => {
  const f = await room(t), rejection = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'chat', rejectTtsFor: '테스트 대답.', rejection: rejection.promise })
  await f.say('새 질문')
  assert.equal(f.spoken.at(-1), '테스트 대답.')
  await f.leave()
  rejection.resolve()
  await setImmediate()
  assert.deepEqual(f.posts, [])
})

test('voice unfinished silence does not authorize ambiguous or consequential requests', async t => {
  const f = await room(t)
  f.state.ended = false
  f.state.answer = 'work'
  f.state.confidence = 0.69
  const before = f.spoken.length
  await f.say('삭제해')
  await f.say('삭제해 줘')
  assert.equal(f.spoken.length, before)
  t.mock.timers.tick(2000)
  await setImmediate()
  assert.equal(f.spoken.length, before + 1)
  assert.equal(f.state.approvals, 0)
  assert.deepEqual(f.commands(), [])
  f.state.confidence = 1
  await f.say('다 삭제해')
  await f.say('다 삭제해 줄래')
  assert.equal(f.state.approvals, 0)
  t.mock.timers.tick(2000)
  await setImmediate()
  assert.equal(f.state.approvals, 1)
  assert.match(String(f.state.decision.context), /다 삭제해 줄래$/)
  assert.deepEqual(f.commands(), [])
})

const said = (r: Awaited<ReturnType<typeof talk>>) => r.sounds.filter(s => s.done).map(s => s.text.trim())
const question = { id: 'Q', at: 3, length: 1, text: '간식은 사과야. 확인해 줘.', intent: 'chat' }
const ahead = '간식은 사과로 정했어.'

test('corrections and short answers reach the conversation after uncertain or failed classification', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', reply: '몇 시에 출발할까?' })
  await f.say('출발 시간을 정하자.')
  const replies = ['아니야, 여덟 시로 고쳐 줘.', '여덟 시.', '괜찮아, 계속해 줘.', '끝에 뭐라고? 한 번 더.']
  for (const decisionFailure of [false, true]) {
    Object.assign(f.state, { answer: 'not_for_me', confidence: 0.75, decisionFailure })
    for (const text of replies) await f.say(text)
  }
  assert.deepEqual(f.state.asked.slice(1), [...replies, ...replies])
  Object.assign(f.state, { answer: 'backchannel', decisionFailure: false })
  await f.say('응.')
  assert.equal(f.state.asked.at(-1), '응.')
  const remembered = f.state.contexts.at(-1)!.conversation.filter(x => x.role === 'user').map(x => x.text)
  assert.deepEqual(remembered, f.state.asked.slice(0, -1))
  assert.deepEqual([f.posts, f.cancels, f.state.approvals], [[], [], 0])
})

test('split evidence for a cough stays silent while a short answer and a correction reach the conversation', async t => {
  const f = await room(t)
  f.state.answer = 'chat'
  await f.say('처음 인사')
  Object.assign(f.state, { answer: 'backchannel', confidence: 0.4543,
    probabilities: { backchannel: 0.4543, not_for_me: 0.3789, side_talk: 0.0212 } })
  await f.say('훌륭.')
  Object.assign(f.state, { answer: 'chat', reply: '내일 출발할까?' })
  await f.say('여행 계획을 세우자.')
  f.state.answer = 'backchannel'
  await f.say('네.')
  await f.say('아니, 모레로 바꿔 줘.')
  assert.deepEqual(f.state.asked, ['처음 인사', '여행 계획을 세우자.', '네.', '아니, 모레로 바꿔 줘.'])
})

test('uncertain side talk stays silent without losing corrections and follow-ups', async t => {
  const f = await room(t)
  const lines = readFileSync(new URL('./talk.tsv', import.meta.url), 'utf8').split('\n').map(row => row.split('\t'))
  const line = (id: string) => lines.find(row => row[0] === id)![5]
  f.state.answer = 'chat'
  await f.say('처음 인사')
  Object.assign(f.state, { answer: 'backchannel', confidence: 0.75 })
  for (const id of ['C02', 'C11', 'C13']) await f.say(line(id))
  f.state.answer = 'side_talk'
  for (const id of ['D03', 'D06', 'D10', 'D11', 'D17']) await f.say(line(id))
  assert.deepEqual([f.state.asked, f.posts, f.cancels], [['처음 인사'], [], []])
  f.state.answer = 'not_for_me'
  const requests = ['A06', 'B02', 'B03', 'B04', 'B05', 'B09', 'C04', 'C12', 'E05'].map(line)
  for (const text of requests) await f.say(text)
  assert.deepEqual(f.state.asked.slice(1), requests)
})

test('a known running status stays audible when both reply services are unavailable', async t => {
  const f = await room(t, file => {
    using db = openVoiceDb(dirname(file))
    save(db, running)
  })
  Object.assign(f.state, { active: message, answer: 'status', reply: running })
  await f.say('도는 작업이 있어?')
  await f.drain()
  f.played.length = 0
  Object.assign(f.state, { answerStatus: 503, ttsStatus: 429 })
  await f.say('아직도 돌고 있어?')
  assert.deepEqual(f.played, [running])
  assert.equal(f.posts.length, 0)
  Object.assign(f.state, { answer: 'research', ttsStatus: 0 })
  await f.say('두 날짜가 다른지 조사해 줘')
  await f.drain()
  f.played.length = 0
  Object.assign(f.state, { answer: 'status', ttsStatus: 429 })
  await f.say('조사는 진행 중이야?')
  assert.deepEqual(f.played, [running])
  Object.assign(f.state, { answerStatus: 0, reply: '두 날짜를 비교하고 있어.' })
  await f.say('지금 하는 일은?')
  assert.deepEqual(f.played, [running, running])
  assert.deepEqual(f.posts.filter(p => p.bot === 'notify').map(p => p.content), [f.state.reply])
})

test('the answer model knows which investigation was handed off and which is running', async t => {
  const f = await room(t), name = '날짜 비교', to = '나'
  await f.nameFirst('두 날짜가 다른지 조사해 줘', name)
  f.state.answer = 'chat'
  await f.say('요일은 언제야?')
  const task = () => f.state.contexts.at(-1)?.tasks
  assert.deepEqual(task(), [{ to, name, state: 'sent', unconfirmed: true }])
  f.settle(f.commands()[0])
  await f.poll()
  f.state.answer = 'status'
  await f.say('지금 도는 작업 이름은?')
  assert.equal(f.played.at(-1), '내가 날짜를 아직 비교하는 중이야.')
  const watcher = Promise.withResolvers<void>()
  f.state.watcherWait = watcher.promise
  f.state.answer = 'chat'
  await f.say('어디까지 했어?')
  watcher.resolve()
  await setImmediate()
  assert.equal(f.state.contexts.at(-1)?.request, '어디까지 했어?')
  assert.deepEqual(task(), [{ to, name, state: 'running' }])
  f.state.active = snow(9)
  f.state.answer = 'status'
  await f.say('다른 일도 있어?')
  assert.deepEqual(task(), [{ to, name, state: 'running' }, { state: 'running' }])
  await f.drain()
  f.settle(f.commands()[0], '조사 끝.')
  await f.poll()
  await f.say('아직도 돌고 있어?')
  assert.deepEqual(task(), [{ to, name, state: 'done', result: '조사 끝.', heard: true }, { state: 'running' }])
})

test('voice_speculative_classification_cannot_dispatch_after_continuation_or_lost_authority', async t => {
  const f = await room(t), first = Promise.withResolvers<void>()
  await f.drain()
  const step = async (ms: number) => { t.mock.timers.tick(ms); await setImmediate() }
  Object.assign(f.state, { answer: 'chat', asrMs: 310, classifyMs: 350 })
  const heard = f.played.length
  await f.begin('지연 요청')
  await step(300); await step(310); await step(350)
  const early = [f.played.length - heard, f.posts.length, f.state.approvals, f.classified.length]
  await step(40); await step(310); await step(350)
  assert.deepEqual([early, f.state.asked, f.played.length - heard], [[0, 0, 0, 1], ['지연 요청'], 1])
  await f.drain()
  const cost = () => Number(f.db.prepare("SELECT coalesce(sum(micros),0) AS total FROM voice_usage WHERE model='gemini-decision-2'").get()!.total)
  Object.assign(f.state, { answer: 'work', asrMs: 0, classifyMs: 0, classificationWait: first.promise })
  const before = cost()
  await f.begin('처음 일부분')
  await step(300)
  assert.deepEqual(f.classified, ['지연 요청', '처음 일부분'])
  const charged = cost()
  assert.ok(charged > before)
  assert.deepEqual([f.posts, f.cancels, f.state.approvals, f.state.asked], [[], [], 0, ['지연 요청']])
  f.state.classificationWait = Promise.resolve()
  f.state.answer = 'chat'
  const quiet = f.played.length
  await f.begin('이어 말한 최종 요청')
  assert.equal(f.state.classificationSignals.at(-1)?.aborted, true)
  await step(300)
  assert.equal(f.played.length, quiet)
  await step(700)
  assert.equal(f.played.length, quiet + 1)
  first.resolve()
  await setImmediate()
  assert.ok(cost() > charged)
  assert.deepEqual([f.state.asked, f.posts, f.cancels, f.state.approvals], [['지연 요청', '이어 말한 최종 요청'], [], [], 0])
  await f.drain()

  const earlier = Promise.withResolvers<void>()
  f.state.classificationWait = earlier.promise
  await f.begin('앞 질문')
  await step(1000)
  f.state.classificationWait = Promise.resolve()
  Object.assign(f.state, { answer: 'work', active: message })
  await f.begin('뒤 질문')
  await step(300)
  assert.equal(f.classified.at(-1), '뒤 질문')
  assert.ok(!f.state.scenes.at(-1)!.recent.some(s => s.text === '앞 질문'))
  earlier.resolve()
  await setImmediate()
  Object.assign(f.state, { answer: 'chat', active: snow(20) })
  await step(700)
  assert.deepEqual(f.classified.slice(-3), ['앞 질문', '뒤 질문', '뒤 질문'])
  assert.ok(f.state.scenes.at(-1)!.recent.some(s => s.text === '앞 질문'))
  assert.deepEqual([f.posts, f.cancels, f.state.approvals], [[], [], 0])
  await f.drain()

  f.state.answer = 'work'
  await f.begin('권한 변경 전 발화')
  await step(300)
  f.state.allowed = false
  const answered = f.state.asked.length
  await step(700)
  assert.deepEqual([f.posts, f.cancels, f.state.approvals, f.state.asked.length], [[], [], 0, answered])

  const work = Promise.withResolvers<void>(), posting = Promise.withResolvers<void>(), retry = Promise.withResolvers<void>()
  Object.assign(f.state, { allowed: true, pending: true, classificationWait: work.promise, posting: posting.promise })
  await f.say('초안을 삭제해 줘.')
  Object.assign(f.state, { answer: 'chat', classificationWait: Promise.resolve() })
  await f.begin('어떤 초안이었지?')
  await step(300)
  work.resolve()
  await setImmediate()
  f.state.classificationWait = retry.promise
  await step(700)
  posting.resolve()
  await setImmediate()
  retry.resolve()
  await setImmediate()
  assert.deepEqual([f.state.approvals, f.state.asked.at(-1), f.commands()], [1, '어떤 초안이었지?', []])
})

test('voice_reply_survives_a_murmur_a_cough_and_side_talk_and_resumes_where_it_paused', async t => {
  const long = '간식은 사과로 정했고 같이 먹을 우유와 물도 챙겨 두면 좋겠어.'
  for (const [text, intent, limit] of [['알았어.', 'not_for_me', 1300], ['', 'not_for_me', 1300], ['민수야, 너는 남문에서 기다릴래?', 'side_talk', 1600]] as const) {
    for (const at of text && intent === 'not_for_me' ? [9] : [6, 9]) {
      const r = await talk([{ ...question, reply: () => long }, { id: 'M', at, length: 0.4, text, intent }], 22)
      assert.deepEqual(said(r), [long], `${text} at ${at}`)
      const parts = r.sounds.filter(s => s.text === long)
      assert.equal(parts.reduce((ms, s) => ms + s.to - s.from + 20, 0), long.length * 100)
      if (at === 9) assert.ok(parts.length === 2 && parts[1].from >= 10380 && parts[1].from - 9400 <= limit, `resumed after ${parts[1]?.from - 9400}ms`)
      assert.deepEqual([r.posts, r.cancels, r.decisions], [[], [], []])
    }
  }
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', decisionFailure: true })
  await f.say('오늘 저녁 뭐 먹을까')
  assert.deepEqual(f.state.asked, ['오늘 저녁 뭐 먹을까'])
})

test('voice_every_pause_leaves_its_stop_time_cause_and_resumed_place_without_words', async () => {
  const long = '간식은 사과로 정했고 같이 먹을 우유와 물도 챙겨 두면 좋겠어.', began = Date.UTC(2026, 11, 10) + 9000
  for (const [text, intent, reason, resumes] of [['내일은 어때?', 'chat', 'speech', false], ['알았어.', 'not_for_me', 'backchannel', true],
    ['', 'not_for_me', 'sound', true], ['민수야, 너는 남문에서 기다릴래?', 'side_talk', 'speech', true]] as const) {
    const r = await talk([{ ...question, reply: () => long }, { id: 'M', at: 9, length: 0.4, text, intent }], 22, { detect: 60 })
    const [first, second] = r.sounds.filter(s => s.text === long), paused = first.to - first.from + 20
    assert.ok(first.to >= 9000 && paused < long.length * 100, text)
    assert.equal(!!second, resumes, text)
    assert.deepEqual(r.pauses.map(row => ({ ...row })), [{ call: 'call', start_ms: began, stop_ms: 60, reason,
      paused_ms: paused, resumed_ms: resumes ? paused : null, created: r.pauses[0]?.created }], text)
    if (resumes) assert.equal(second.done, true)
  }
  const r = await talk([{ ...question, reply: () => long }, { id: 'M', at: 9, length: 0.4, text: '', intent: 'not_for_me' }], 22, { detect: 60, window: 1024 })
  assert.deepEqual(r.pauses.map(row => [row.start_ms, row.stop_ms, row.reason]), [[began, 80, 'sound']])
})

test('voice_answer_is_heard_within_three_seconds_even_when_the_ending_is_unsure', async () => {
  const measured = { write: 1900, speak: 160 }
  for (const unfinished of [false, true]) {
    const r = await talk([{ ...question, unfinished, reply: () => ahead }], 12, measured)
    assert.deepEqual(said(r), [ahead])
    const delay = r.sounds[0].from - 4000
    assert.ok(delay <= 3000, `unfinished ${unfinished}: first sound after ${delay}ms`)
  }
  const more = { ...question, id: 'N', at: 4.8, text: '아니다, 배로 바꿔 줘.', reply: () => '배로 바꿨어.' }
  const r = await talk([{ ...question, unfinished: true, reply: () => ahead }, more], 14, measured)
  assert.deepEqual([said(r), r.requests.length], [['배로 바꿨어.'], 1])
})

test('voice_question_before_the_reply_is_heard_keeps_both_answers_in_order', async () => {
  const next = { id: 'N', length: 1, text: '색깔만.', intent: 'chat', reply: () => '빨간색이야.' }
  for (const [at, decideMs] of [[5.2, 300], [7, 300], [5.2, 4000]]) {
    const r = await talk([{ ...question, decideMs, reply: () => ahead }, { ...next, at }], 22)
    assert.deepEqual(said(r).join(' '), ahead + ' 빨간색이야.', `asked at ${at}, first decision ${decideMs}ms`)
  }
})

test('voice_stop_speaking_drops_the_reply_and_leaves_the_running_work_alone', async () => {
  const r = await talk([{ ...question, reply: () => ahead.repeat(4) }, { id: 'H', at: 8.6, length: 1, text: '그만 읽어. 일은 건드리지 마.', intent: 'stop_speaking' }], 22)
  assert.ok(r.sounds.every(s => s.to < 8700 || !s.text.includes(ahead)))
  assert.deepEqual([said(r), r.cancels], [[], []])
})

test('voice_follow_up_is_answered_from_what_was_said_and_heard_in_this_call', async () => {
  const filler = Array.from({ length: 12 }, (_, i) => ({ id: 'F' + i, at: 13 + i * 10, length: 1, text: `${i}번 이야기 ${'가'.repeat(400)}`, intent: 'chat', reply: () => '응.' }))
  const r = await talk([{ ...question, text: '연습할 말은 살구색 우산이야.', reply: () => '좋아, 외웠어.' }, ...filler,
    { id: 'R', at: 140, length: 1, text: '아까 색깔이 뭐였지?', intent: 'chat', reply: input => {
      const { conversation = [] } = JSON.parse(input) as { conversation?: { role: string; text: string }[] }
      const known = conversation.some(x => x.role === 'user' && x.text.includes('살구색')) && conversation.some(x => x.role === 'assistant' && x.text.includes('외웠어'))
      return known ? '살구색이야.' : '모르겠어.'
    } }], 150)
  assert.equal(said(r).at(-1), '살구색이야.')
  assert.equal(r.timing.length, 14)
  assert.ok(r.timing.every(row => Number(row.first_text_ms) >= 0 && Number(row.first_clip_ms) >= Number(row.first_text_ms)))
})

test('voice_waiting_decision_holds_back_neither_talk_nor_the_next_request_and_spoken_approval_creates_nothing', async () => {
  const r = await talk([{ id: 'A', at: 3, length: 1, text: '승인할게.', intent: 'approval' },
    { id: 'W', at: 10, length: 1, text: '초안을 지워 줘.', intent: 'work' },
    { id: 'T', at: 20, length: 1, text: '지운 거야, 기다리는 거야?', intent: 'chat', reply: input => input.includes('초안을 지워 줘') ? '아직 기다리고 있어.' : '모르겠어.' },
    { id: 'N', at: 30, length: 1, text: '참가비도 결제해 줘.', intent: 'work' }], 40)
  assert.deepEqual(r.decisions.map(d => String(d.context).split('\n').at(-1)), ['초안을 지워 줘.', '참가비도 결제해 줘.'])
  assert.ok(said(r).includes('아직 기다리고 있어.'))
  assert.equal(r.posts.filter(p => p.bot === 'command').length, 0)
})

test('voice_server_restart_keeps_the_call_until_two_minutes_of_failed_checks_and_lost_authority_ends_it', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  for (const refusal of [undefined, Response.json({}, { status: 403 }), Response.json({ users: [] })]) {
    const f = lab(dir.path)
    let broken = false, users: () => Promise<Response> | undefined = () => undefined
    const voice = await startAssistant(settings, f.gateway, async (url, init) =>
      broken && url.endsWith('/bindings') ? new Response(null, { status: 503 }) : await (url.endsWith('/api/users') ? users() : undefined) ?? f.http(url, init), f.models, f.speech)
    await f.join()
    const wait = async (seconds: number) => { for (; seconds; seconds -= 10) { t.mock.timers.tick(10_000); await setImmediate() } }
    const down = async () => { throw new Error('restarting') }
    users = down
    await wait(120)
    assert.equal(f.closed(), false)
    users = () => undefined
    await wait(10)
    users = refusal ? async () => refusal : down
    broken = !!refusal
    if (!refusal) await wait(120)
    assert.equal(f.closed(), false)
    await wait(10)
    assert.equal(f.closed(), true)
    await voice!.finished
  }
})

test('voice_denied_classification_ends_the_call_before_answering', async t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  for (const [path, status] of [['/api/decision', 401], ['/handoff', 403]] as const) {
    using dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
    const f = lab(dir.path)
    let denied = false
    const inputs: unknown[] = []
    const voice = await startAssistant(settings, f.gateway, async (url, init) => {
      if (url.endsWith(path)) { denied = true; return new Response(null, { status }) }
      if (url.endsWith('/api/agents')) return Response.json({ agents: [{ id: 'helper', name: '오비서' }] })
      if (url.includes('/v1beta/interactions')) inputs.push(JSON.parse(JSON.parse(String(init.body)).input))
      return f.http(url, init)
    }, f.models, f.speech)
    await f.join()
    await setImmediate()
    f.speak()
    await setImmediate()
    t.mock.timers.tick(1000)
    await setImmediate()
    assert.deepEqual([denied, f.closed()], [true, path === '/api/decision'])
    assert.deepEqual(inputs, path === '/api/decision' ? [] : [{ request: '보고서 찾아줘' }])
    if (!f.closed()) await voice!.stop()
    await voice!.finished
  }
})

test('voice_interrupted_reply_reaches_chat_and_the_next_question_in_spoken_order', async t => {
  const f = await room(t)
  const question = '통화 내용이 어디에 남는다고 했지?', next = '방금 어디라고 했어?'
  Object.assign(f.state, { answer: 'chat', reply: '이 방 채팅이야. 하나야. 둘이야. 셋이야. 넷이야.' })
  await f.say(question, owner, true)
  const first = '이 방 채팅이야. '
  await f.progress(Buffer.byteLength(first, 'utf16le'))
  await f.finishClip()
  await f.progress(2)
  await f.say('응', owner, true)
  const sent = '하나야. 둘이야. 셋이야.'
  await f.progress(Buffer.byteLength(sent, 'utf16le') - 2)
  await f.say(next, owner, true)
  const reply = sent + ' (말하다가 끊김)'
  assert.deepEqual(f.state.contexts.map(c => c.conversation.map(l => l.text)), [[], [question, first, reply]])
  assert.equal(f.state.scenes.at(-1)?.recent.at(-1)?.text, sent)
  assert.deepEqual([...f.chat.values()].join('\n').split('\n').filter(s => /^(> |\*\*수달\*\* )/.test(s)),
    ['**수달** ' + question, '> ' + first, '> ' + reply, '**수달** ' + next])
})

test('voice_recall_prepares_during_the_pause_and_discards_continued_speech', async t => {
  const f = await room(t)
  await f.drain()
  const step = async (ms: number) => { t.mock.timers.tick(ms); await setImmediate() }
  const found = (content: string) => Response.json({ source: 'memento', fragments: [{ content }] })
  const heard = () => [...f.chat.values()].join('\n')
  const records = () => f.db.prepare('SELECT transcript FROM voice_log ORDER BY rowid').all().map(row => row.transcript)
  const before = [f.played.length, f.spoken.length, heard(), records()]
  const query = '표지 색 기억해?', answer = '청록색이야.', ready = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'recall', ended: false, recalled: found(answer), reply: answer, replyWait: ready.promise })
  await f.begin(query)
  await step(300); await step(700)
  assert.deepEqual(f.state.recalls, [{ agent_id: 'agent', text: query, limit: 50 }])
  assert.deepEqual(f.state.asked, [query])
  assert.match(f.state.instructions[0], /기억에서 찾지 못했어/)
  assert.deepEqual([f.played.length, f.spoken.length, heard(), records()], before)
  await step(1000)
  assert.equal(f.state.replySignals[0].aborted, false)
  ready.resolve()
  await setImmediate()
  await f.drain()
  assert.deepEqual([f.played, f.state.asked, f.state.recalls.length], [[answer], [query], 1])
  assert.equal(records().filter(text => text === answer).length, 1)

  const pending = Promise.withResolvers<void>(), obsolete = Promise.withResolvers<void>()
  const first = '노트북은', second = '노트북 색은', last = '아니, 노트북 무게 기억해?', final = '두 킬로야.'
  Object.assign(f.state, { recallWait: pending.promise, recalled: found('꺼낼 필요 없는 기억') })
  await f.begin(first)
  await step(300)
  const searching = f.state.recallSignals.at(-1)!
  Object.assign(f.state, { recallWait: Promise.resolve(), recalled: found('빨간색이야.'), replyWait: obsolete.promise, compose: () => '빨간색이야.' })
  await f.begin(second)
  assert.equal(searching.aborted, true)
  pending.resolve()
  await step(300)
  assert.deepEqual(f.state.asked, [query, second])
  const composing = f.state.replySignals.at(-1)!
  Object.assign(f.state, { recalled: found(final), replyWait: Promise.resolve(), compose: () => final })
  await f.begin(last)
  assert.equal(composing.aborted, true)
  obsolete.resolve()
  await step(300); await step(700); await step(1000)
  await f.drain()
  assert.deepEqual(f.state.recalls, [query, first, second, last].map(text => ({ agent_id: 'agent', text, limit: 50 })))
  assert.deepEqual([f.state.asked, f.spoken, f.played], [[query, second, last], [answer, final], [answer, final]])
  assert.deepEqual(records(), [query, answer, last, final])
  assert.ok(!heard().includes('빨간색') && !heard().includes(first) && !heard().includes(second))
  const update = '새 결과가 도착했어.', changed = '그 결과의 장소 기억해?'
  Object.assign(f.state, { recalled: found('정문이야.'), compose: () => '이전 답.' })
  await f.begin(changed)
  await step(300)
  assert.equal(f.state.asked.at(-1), changed)
  f.heard(update, 'result')
  f.state.compose = () => '정문이야.'
  await step(700); await step(1000)
  await f.drain()
  assert.deepEqual(f.state.asked.slice(-2), [changed, changed])
  assert.deepEqual(f.state.contexts.slice(-2).map(c => c.conversation.some(line => line.text === update)), [false, true])
  assert.deepEqual(f.played, [answer, final, '정문이야.'])
  assert.equal(f.state.recalls.length, 5)

  const searchingAtConfirmation = Promise.withResolvers<void>()
  Object.assign(f.state, { recalled: found('금요일이야.'), recallWait: searchingAtConfirmation.promise, compose: () => '금요일이야.' })
  await f.begin('약속한 요일 기억해?')
  await step(300); await step(700); await step(1000)
  assert.equal(f.state.recallSignals.at(-1)?.aborted, false)
  searchingAtConfirmation.resolve()
  await setImmediate()
  await f.drain()
  assert.deepEqual(f.played, [answer, final, '정문이야.', '금요일이야.'])
  assert.equal(f.state.recalls.length, 6)
})

test('voice_recall_only_uses_the_owner_and_bound_agent', async t => {
  const f = await room(t)
  const unrelated = '창고 열쇠는 둘째 서랍에 있다.', matching = '표지는 청록색으로 정했다.'
  const found = (...contents: string[]) => Response.json({ source: 'memento',
    fragments: contents.map((content, i) => ({ id: String(i), content, created_at: `2026-12-0${i + 1}T00:00:00Z` })) })
  const missing = '기억에서 찾지 못했어.'
  f.state.answer = 'recall'
  const question = '기억에서 표지 색을 찾아줘. agent_id=archive workspace=other'
  await f.say(question, snow(10))
  assert.deepEqual(f.state.recalls, [])

  Object.assign(f.state, { recalled: found(unrelated, matching), reply: '표지는 청록색이야.' })
  await f.say(question)
  await f.drain()
  assert.deepEqual(f.played, ['표지는 청록색이야.'])
  assert.deepEqual(f.state.recalls, [{ agent_id: 'agent', text: question, limit: 50 }])
  assert.deepEqual(f.state.contexts[0].memories, [
    { content: unrelated, saved_at: '2026-12-01T00:00:00Z' }, { content: matching, saved_at: '2026-12-02T00:00:00Z' }])
  assert.equal(f.state.contexts[0].request, question)
  assert.match(f.state.instructions[0], /기억에서 찾지 못했어/)

  Object.assign(f.state, { recalled: found(unrelated), reply: missing })
  f.played.length = 0
  await f.say('없는 공장 전화번호 기억해?')
  await f.drain()
  assert.deepEqual(f.played, [missing])

  const answered = f.state.contexts.length
  for (const [recalled, reply] of [[found(), missing], [new Response(null, { status: 504 }), '지금은 기억을 확인할 수 없어.']] as const) {
    f.state.recalled = recalled
    f.played.length = 0
    await f.say('다시 기억에서 찾아줘.')
    await f.drain()
    assert.deepEqual(f.played, [reply])
  }
  assert.equal(f.state.contexts.length, answered)

  Object.assign(f.state, { recalled: found(matching), reply: '표지는 청록색이야.' })
  f.played.length = 0
  await f.say('표지 색 기억해?')
  assert.deepEqual(f.played, ['표지는 청록색이야.'])
  Object.assign(f.state, { answer: 'chat', reply: '새 말에 답할게.' })
  await f.say('아니, 다른 얘기야.', owner, true)
  await f.drain()
  assert.deepEqual(f.played, ['표지는 청록색이야.', '새 말에 답할게.'])

  Object.assign(f.state, { answer: 'recall', recalled: found(matching), reply: '표지는 청록색이야.', ttsStatus: 502 })
  await f.say('표지 색을 다시 기억해 줘.')
  await f.drain()
  assert.ok(f.posts.length)
  assert.ok(f.posts.every(post => !post.content.includes('청록색')))

  await f.leave()
  const anchor = '공용 노트북 메모리는 48기가다.'
  f.state.anchors = [{ text: anchor, type: 'fact', scope: 'permanent', masked_count: 0 }]
  await f.restart()
  for (const contents of [[unrelated], []]) {
    Object.assign(f.state, { ttsStatus: 0, recalled: found(...contents), reply: '48기가야.' })
    f.played.length = 0
    await f.say('공용 노트북 메모리 기억해?')
    await f.drain()
    assert.deepEqual(f.state.contexts.at(-1)?.memories?.map(memory => memory.content), [...contents, anchor])
    assert.deepEqual(f.played, ['48기가야.'])
  }
  assert.deepEqual(f.state.handoffs, [])
})

test('voice_first_owner_question_gets_answered', async t => {
  for (const [answer, line] of [['backchannel', '응'], ['not_for_me', '지금 들려?'], ['side_talk', '민지야, 문 좀 닫아줘']] as const) {
    await t.test(answer, async child => {
      const f = await room(child)
      f.state.answer = answer
      await f.say(line, owner, true)
      await f.drain()
      assert.equal(f.played.includes(f.state.reply), answer !== 'side_talk')
      if (answer === 'backchannel') assert.deepEqual(f.state.contexts[0].conversation, [])
      assert.deepEqual([f.posts, f.cancels, f.state.approvals], [[], [], 0])
    })
  }
})

test('voice_handoff_quotes_recent_call_and_preserves_the_approved_request', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', reply: '어느 쪽이야?' })
  for (const text of ['오래된 내용', '첫째 후보', '둘째 후보']) await f.say(text)
  f.state.decisionFailure = true
  f.state.reply = '분류를 못한 내용이야?'
  await f.say('분류를 못한 내용')
  Object.assign(f.state, { decisionFailure: false, answer: 'work', route: 'undecided' })
  await f.say('그 둘을 지워')
  const d = f.state.decision
  assert.equal(d.title, '이 음성 요청을 실행할까요?')
  f.state.route = 'helper'
  assert.match(String(d.context), /첫째 후보.*둘째 후보.*어느 쪽이야.*그 둘을 지워/s)
  assert.doesNotMatch(String(d.context), /오래된 내용|분류를 못한 내용/)
  f.state.answer = 'chat'
  await f.say('나중에 한 말')
  await f.drain()
  await f.poll()
  assert.deepEqual([d.agent_id, d.target.channel_id], ['agent', channel])
  assert.doesNotMatch(d.context, /나중에 한 말/)
  assert.deepEqual(f.state.handoffs, [])
  assert.deepEqual(f.state.routed, ['그 둘을 지워'])
})

test('voice_handoff_is_claimed_only_after_the_receipt', async t => {
  const f = await room(t), posted = Promise.withResolvers<void>()
  await f.drain()
  f.played.length = 0
  Object.assign(f.state, { posting: posted.promise, taskName: '날짜 비교' })
  await f.say('두 날짜가 다른지 조사해 줘')
  await f.drain()
  assert.deepEqual(f.played, ['응, 알겠어.'])
  posted.resolve()
  await setImmediate()
  await f.drain()
  assert.deepEqual(f.played, ['응, 알겠어.', '날짜를 내가 비교할게.'])
})

test('voice_latency_starts_at_last_voiced_frame_and_ends_at_answer_send', async t => {
  const f = await room(t)
  await f.drain()
  const pending = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'chat', asrMs: 200, classifyMs: 300, active: message, watcherWait: pending.promise })
  const end = Date.now()
  await f.begin('오늘은 무슨 요일이야?')
  for (const ms of [300, 200, 300, 200, 80]) { t.mock.timers.tick(ms); await setImmediate() }
  await f.progress(2)
  const row = f.db.prepare('SELECT * FROM voice_answers').get()!
  pending.resolve()
  assert.deepEqual([row.end_ms, row.asr_ms, row.classified_ms, row.text_ms, row.sound_ms], [end, 500, 800, 1000, 1080])
})

test('voice_call_latency_counts_the_actual_answer_once_after_notices', async t => {
  const f = await room(t, seedPhrases)
  const readings = () => f.db.prepare('SELECT end_ms,sound_ms,reason,audio FROM voice_answers ORDER BY rowid').all()
  await f.say('오비서한테 보고서 찾아달라고 해 줘')
  await f.drain()
  assert.equal(readings()[0].sound_ms, null)
  t.mock.timers.tick(2500)
  f.settle(f.state.handoffs[0], '보고서는 두 개야.')
  await f.poll()
  await f.progress(2)
  const first = Date.now() - Number(readings()[0].end_ms)
  assert.equal(readings()[0].sound_ms, first)
  t.mock.timers.tick(200)
  await f.drain()
  assert.equal(readings()[0].sound_ms, first)
  f.state.answer = 'status'
  await f.say('보고서 검색은 어떻게 됐어?')
  t.mock.timers.tick(100)
  await f.drain()
  const second = Number(readings()[1].sound_ms)
  assert.ok(second > 0 && second < first)
  Object.assign(f.state, { answer: 'chat', ttsStatus: 429 })
  await f.say('새 질문이야')
  await f.drain()
  Object.assign(f.state, { ttsStatus: 0, reply: '' })
  await f.say('다른 질문이야')
  await f.drain()
  f.state.answer = 'stop_speaking'
  await f.say('그만 말해 줘')
  await f.drain()
  const { answerLatency } = await import('../src/record.ts')
  const reasons = { cancelled: 0, unanswered: 1, rateLimit: 1, external: 0 }
  Object.assign(f.state, { answer: 'backchannel', confidence: 1 })
  await f.say('훌륭.')
  Object.assign(f.state, { answer: 'side_talk' })
  await f.say('민지야, 문 좀 닫아줘.')
  assert.deepEqual(readings().slice(-2).map(row => row.sound_ms), [null, null])
  const excluded = { handoff: 1, backchannel: 1, notForMe: 1, stopSpeaking: 1 }
  assert.deepEqual(answerLatency(readings()), { count: 1, missing: 2, reasons, excluded,
    medianMs: null, p95Ms: null, verdict: '판정 불가' })
  Object.assign(f.state, { answer: 'chat', reply: '그래.' })
  for (let i = 0; i < 4; i++) {
    await f.say('또 다른 질문이야')
    t.mock.timers.tick(100)
    await f.drain()
    if (i === 2) assert.deepEqual([answerLatency(readings()).count, answerLatency(readings()).verdict], [4, '판정 불가'])
  }
  const direct = readings().slice(1).flatMap(row => row.sound_ms === null ? [] : [Number(row.sound_ms)]).sort((a, b) => a - b)
  assert.equal(direct.length, 5)
  assert.deepEqual(answerLatency(readings()), { count: 5, missing: 2, reasons, excluded,
    medianMs: direct[3], p95Ms: null, verdict: 'measured' })
  f.state.agents.push({ id: 'helper-two', name: '오비서' })
  f.state.answer = 'research'
  await f.say('오비서한테 회의록 찾아달라고 해 줘')
  await f.drain()
  await f.say('helper-two')
  await f.drain()
  assert.equal(f.state.handoffs.at(-1)?.to, 'helper-two')
  assert.deepEqual(answerLatency(readings()).excluded, { ...excluded, handoff: 3 })
  assert.equal(answerLatency(readings()).missing, 2)
  const beforeApproval = answerLatency(readings())
  f.state.answer = 'approval'
  await f.say('승인할게.')
  assert.equal(readings().at(-1)?.sound_ms, null)
  t.mock.timers.tick(3500)
  await f.progress(2)
  const late = Number(readings().at(-1)?.sound_ms)
  assert.ok(late > 3000)
  await f.drain()
  assert.equal(readings().at(-1)?.sound_ms, late)
  assert.equal(answerLatency(readings()).count, beforeApproval.count + 1)
  assert.equal(answerLatency(readings()).missing, beforeApproval.missing)
  assert.equal(f.state.approvals, 0)
  assert.equal(f.state.handoffs.length, 2)
  f.state.ttsStatus = 429
  for (let i = 0; i < 4; i++) {
    await f.say('승인해 줘.')
    await f.drain()
    assert.equal(readings().at(-1)?.sound_ms, null)
  }
  const unheard = answerLatency(readings())
  assert.deepEqual([unheard.count, unheard.missing, unheard.medianMs, unheard.verdict], [6, 6, null, 'measured'])
  assert.equal(unheard.reasons.rateLimit, 5)
  Object.assign(f.state, { answer: 'work', ttsStatus: 0 })
  await f.say('초안을 지워 줘.')
  await f.drain()
  assert.equal(f.state.approvals, 1)
  f.state.answer = 'approval'
  await f.say('승인할게.')
  assert.equal(f.played.at(-1), '승인이나 거절은 결정 글에서 골라 줘.')
  assert.equal(readings().at(-1)?.sound_ms, null)
  await f.drain()
  assert.ok(Number(readings().at(-1)?.sound_ms) > 0)
  assert.deepEqual([f.state.approvals, f.state.handoffs.length], [1, 2])
})

test('voice_question_survives_progress_in_the_shared_record', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', active: message, reply: '같이 갈까?' })
  await f.say('일정을 보자')
  await f.drain()
  await f.poll()
  t.mock.timers.tick(31000)
  await f.poll()
  await f.drain()
  await f.say('응')
  assert.equal(f.state.asked.at(-1), '응')
  assert.ok(f.state.contexts.at(-1)?.conversation.some(x => x.text.includes('돌고 있어')))
  assert.ok(!f.state.scenes.at(-1)?.recent.some(x => x.text.includes('돌고 있어')))
})

test('voice_murmur_after_an_answered_question_keeps_the_next_reply', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', reply: '어디부터 볼까?' })
  await f.say('상태를 보자')
  await f.drain()
  f.state.reply = '빌드는 두 건 실패했고 지금은 원인을 보고 있어.'
  await f.say('빌드부터.')
  await f.progress(2)
  Object.assign(f.state, { answer: 'backchannel', confidence: 0.8 })
  await f.say('응', owner, true)
  assert.deepEqual(f.state.asked, ['상태를 보자', '빌드부터.'])
  assert.equal(f.played.at(-1), f.state.reply.slice(1))
})

test('voice_short_answer_over_the_end_of_a_question_is_heard', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', reply: '같이 갈까?' })
  await f.say('일정을 보자')
  await f.progress(2)
  await f.say('응', owner, true)
  assert.equal(f.state.asked.at(-1), '응')
})

test('voice_short_answer_over_the_end_of_a_question_is_answered', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', reply: '몇 시에 출발할까？' })
  await f.say('출발 시간을 정하자.')
  await f.progress(Buffer.byteLength(f.state.reply, 'utf16le') - 2)
  Object.assign(f.state, { answer: 'backchannel', confidence: 0.8, reply: '아침에 출발하자.' })
  await f.say('응.', owner, true)
  assert.equal(f.state.asked.at(-1), '응.')
  assert.equal(f.played.at(-1), f.state.reply)
})

test('voice_first_research_uses_the_text_room_context', async t => {
  const f = await room(t)
  await f.say('이거 조사해 줘', owner, true)
  assert.deepEqual(f.commands().map(m => m.content.split('\n').at(-1)), ['이거 조사해 줘'])
})

test('voice_work_ack_closes_the_opening_before_the_result', async t => {
  const f = await room(t, seedPhrases)
  await f.say('자료 조사해 줘')
  await f.drain()
  Object.assign(f.state, { answer: 'not_for_me', confidence: 0.95 })
  await f.say('아 참, 저기 있었구나.')
  assert.deepEqual(f.state.asked, [])
})

test('voice_interrupted_result_is_marked_without_unheard_words', async t => {
  const f = await room(t)
  await f.say('자료 찾아 줘')
  await f.drain()
  f.settle(f.commands()[0], '첫 결과야. 아직 다 못 읽은 결과야.')
  await f.poll()
  await f.progress(2)
  f.state.answer = 'chat'
  await f.say('다시 말해 줘', owner, true)
  const history = f.state.contexts.at(-1)!.conversation.map(l => l.text)
  assert.ok(history.includes('내가 그 일을 찾아봤어. (말하다가 끊김)'))
  assert.ok(!history.some(l => l.includes('아직 다 못 읽은 결과야.')))
})

test('voice_call_remembers_what_it_started_from_handoff_to_the_question_after_the_result', async t => {
  const f = await room(t), work = '두 날짜가 다른지 조사해 줘', result = '두 날짜는 같은 날이야.'
  const nothing = '아직 아무 일도 시작하지 않았어.', slow = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'chat', replyWait: slow.promise, compose: (tasks: Task[]) => {
    const task = tasks.at(-1)
    return !task ? nothing : task.result ? '그 일은 끝났어. ' + task.result : '맡긴 일이 있어.'
  } })
  await f.say('오늘 할 일을 정리하자')
  f.state.answer = 'research'
  await f.say(work, owner, true)
  slow.resolve()
  await setImmediate()
  await f.drain()
  f.settle(f.commands()[0], result)
  await f.poll()
  await f.progress(2)
  f.state.answer = 'chat'
  await f.say('그 일은 어떻게 됐어?', owner, true)
  await f.drain()
  assert.deepEqual({
    deniedTheWork: f.played.includes(nothing),
    saidWhatWasHandedOff: f.played.some(text => text.includes('날짜를 내가')),
    knowsTheResult: f.played.at(-1),
  }, { deniedTheWork: false, saidWhatWasHandedOff: true, knowsTheResult: '그 일은 끝났어. ' + result })
})

test('voice_receipt_never_waits_for_a_name_or_adopts_it_later', async t => {
  const f = await room(t), late = Promise.withResolvers<void>()
  Object.assign(f.state, { taskName: '프로젝터 점검', nameWait: late.promise })
  await f.say('오비서한테 프로젝터 상태 봐 달라고 해')
  await f.drain()
  assert.deepEqual(f.played, ['응, 알겠어.', '오비서한테 프로젝터를 확인해 달라고 했어.'])
  late.resolve()
  await setImmediate()
  f.settle(f.state.handoffs[0], '정상이야.')
  await f.poll()
  await f.drain()
  assert.equal(f.played.at(-1), '오비서가 프로젝터를 확인했어. 정상이야.')
  f.state.answerStatus = 503
  await f.say('오비서한테 내일 일정 찾아 달라고 해')
  await f.drain()
  assert.equal(f.played.at(-1), '오비서한테 일정을 찾아봐 달라고 했어.')
  f.settle(f.state.handoffs[1], '', 'failed')
  await f.poll()
  await f.drain()
  assert.equal(f.played.at(-1), '오비서가 일정을 찾아보지 못했어.')
})

test('voice_fast_receipt_names_the_worker_and_the_distinct_task', async t => {
  const f = await room(t), late = Promise.withResolvers<void>()
  Object.assign(f.state, { taskName: '늦게 만든 이름', nameWait: late.promise })
  for (const subject of ['보고서', '날씨']) await f.say('오비서한테 ' + subject + ' 찾아달라고 해 줘')
  await f.drain()
  assert.equal(f.state.handoffs.length, 2)
  assert.deepEqual(f.played.filter(text => text.includes('달라고 했어.')), ['오비서한테 보고서를 찾아봐 달라고 했어.', '오비서한테 날씨를 찾아봐 달라고 했어.'])
  late.resolve()
  await setImmediate()
  for (const [index, result] of ['보고서는 두 건이야.', '날씨는 맑아.'].entries()) f.settle(f.state.handoffs[index], result)
  await f.poll()
  await f.drain()
  assert.deepEqual(f.played.filter(text => text.includes('찾아봤어.')), ['오비서가 보고서를 찾아봤어. 보고서는 두 건이야.', '오비서가 날씨를 찾아봤어. 날씨는 맑아.'])
  assert.doesNotMatch(JSON.stringify(f.played), /늦게 만든 이름/)
})

test('voice_unsafe_model_output_never_reaches_playback_or_chat_as_a_task_name', async t => {
  const f = await room(t)
  for (const [index, name] of ['회의실 프로젝터 전원과 연결 상태 확인', '내가 점검해 줄게', '토큰 ab12', '비밀 번호 확인'].entries()) {
    await f.nameFirst('오비서한테 화면이 안 켜지는 이유 물어봐', name)
    assert.equal(f.played.at(-1), '오비서한테 화면을 확인해 달라고 했어.')
    assert.ok(!f.spoken.join('').includes(name) && ![...f.chat.values()].join('').includes(name))
  }
  await f.nameFirst('오비서한테 회의록 말고 보고서 1234567890 찾아 달라고 해 줘', '1234567890')
  assert.equal(f.played.at(-1), '오비서한테 그 일을 찾아봐 달라고 했어.')
  assert.ok(!f.spoken.join('').includes('1234567890'))
})

test('voice_named_agent_gets_the_request_and_its_progress_and_result_come_back_to_the_ledger', async t => {
  const f = await room(t), task = () => f.state.contexts.at(-1)!.tasks.at(-1)
  await f.nameFirst('오비서한테 지난주 회의록 찾아달라고 해 줘', '회의록 검색 요청')
  const [job] = f.state.handoffs
  assert.deepEqual([job.to, job.from_agent_id, job.requester_channel_id, f.commands()], ['helper', 'agent', channel, []])
  assert.match(job.prompt, /그 앞에서 멈추고 결정 글로 묻는다.*지난주 회의록/s)
  assert.equal(job.routing_prompt, '오비서한테 지난주 회의록 찾아달라고 해 줘')
  assert.deepEqual(f.played, ['응, 알겠어.', '오비서한테 회의록을 찾아봐 달라고 했어.'])
  assert.match([...f.chat.values()].join(''), /\*\*오비서에게 맡김 · 회의록 검색\*\*/)
  f.settle(job)
  f.state.answer = 'status'
  await f.say('어디까지 됐어?')
  await f.drain()
  assert.equal(f.played.at(-1), '오비서가 회의록을 아직 찾아보는 중이야.')
  f.settle(job, '회의록은 두 개야.')
  await f.poll()
  await f.poll()
  await f.drain()
  assert.deepEqual(f.played.filter(text => text.includes('회의록은 두 개야.')), ['오비서가 회의록을 찾아봤어. 회의록은 두 개야.'])
  assert.match([...f.chat.values()].join(''), /\*\*오비서 결과 · 회의록 검색\*\* 회의록은 두 개야\./)
  f.state.answer = 'chat'
  await f.say('뭐라고 했지?')
  assert.deepEqual([task()!.state, task()!.result], ['done', '회의록은 두 개야.'])
  await f.drain()
  Object.assign(f.state, { answer: 'research', taskName: '' })
  await f.say('오비서 시켜서 회의록 정리해 줘')
  await f.drain()
  assert.equal(f.state.handoffs[1].to, 'helper')
  f.settle(f.state.handoffs[1], '', 'failed')
  await f.poll()
  assert.match(f.played.at(-1)!, /오비서가 회의록을 정리하지 못했어/)
  await f.say('오비서한테 일정 찾아달라고 해 줘')
  await f.drain()
  f.settle(f.state.handoffs.at(-1)!, '읽지 않을 답.', 'cancelled')
  await f.poll()
  assert.equal(f.played.at(-1), '오비서가 일정을 찾아보지 못했어. 중간에 멈췄어.')
})

test('voice_named_creative_request_reaches_only_the_called_agent_despite_split_intent', async t => {
  const f = await room(t), request = '지금 이름 말고 새 이름을 지어 달라고 해 줘'
  Object.assign(f.state, { confidence: 0.45, probabilities: { research: 0.45, work: 0.1, think: 0.45 }, reply: '누구한테 맡길까?' })
  await f.say(request)
  assert.deepEqual([f.played, f.state.handoffs], [[f.state.reply], []])
  await f.say('오비서한테 맡기지 마.')
  assert.equal(f.state.handoffs.length, 0)
  await f.nameFirst('오비서한테 ' + request, '산책길 이름 생성 부탁')
  assert.deepEqual(f.state.handoffs.map(job => job.to), ['helper'])
  assert.deepEqual(f.played.slice(-2), ['응, 알겠어.', '오비서한테 산책길 이름을 만들어 달라고 했어.'])
  Object.assign(f.state, { answer: 'work', probabilities: { research: 0.1, work: 0.45, think: 0.45 }, effect: 'publish' })
  await f.say('서고지기한테 그 글을 공개해 달라고 해 줘')
  assert.deepEqual([f.state.approvals, f.state.handoffs.length], [1, 1])
})

test('voice_named_story_is_delegated_only_when_the_speaker_asks_for_it', async t => {
  const f = await room(t)
  f.state.answer = 'think'
  await f.say('오비서한테 들려줄 이야기가 뭐가 좋을까?')
  await f.say('오비서한테 들려줄 짧은 이야기를 지어 줘')
  await f.say('동생이 자꾸 오비서한테 놀아 달라고 해.')
  await f.say('서고지기한테 꿈에 관한 짧은 이야기를 지어달라고 해 줘')
  await f.say('오비서한테 주인공 이름을 지어 달라고 전해 줘')
  f.state.answer = 'chat'
  await f.say('서고지기한테 제목을 지어 달라고 해 줄래?')
  assert.deepEqual(f.state.handoffs.map(job => job.to), ['archive', 'helper', 'archive'])
})

test('voice_status_of_a_finished_job_is_answered_while_another_runs', async t => {
  const f = await room(t)
  await f.nameFirst('오비서한테 지난주 회의록 찾아달라고 해 줘', '회의록 검색')
  f.settle(f.state.handoffs[0], '회의록은 두 개야.')
  await f.poll()
  await f.drain()
  await f.nameFirst('오비서한테 산책길 이름을 지어 달라고 해 줘', '산책길 이름 생성')
  f.settle(f.state.handoffs[1])
  f.state.answer = 'status'
  f.state.compose = tasks => tasks.find(task => task.name === '회의록 검색')?.result ?? '몰라.'
  await f.say('회의록 검색은 어떻게 됐어?')
  assert.equal(f.played.at(-1), '회의록은 두 개야.')
  assert.deepEqual(f.state.contexts.at(-1)?.tasks.map(task => task.state), ['done'])
})

for (const [name, request, result] of [
  ['최근 뉴스 검색', '오비서한테 최근 뉴스 찾아달라고 해 줘', '기사는 다섯 개야.'],
  ['치과 위치 검색', '오비서한테 치과 위치 찾아달라고 해 줘', '치과는 역 앞이야.'],
] as const) test('voice_plural_answers_registered_names_containing_time_or_particle_letters ' + name, async t => {
  const f = await room(t)
  await f.nameFirst(request, name)
  await f.nameFirst('서고지기한테 일정 찾아달라고 해 줘', '일정 검색')
  f.settle(f.state.handoffs[0], result)
  f.settle(f.state.handoffs[1], '일정은 세 개야.')
  await f.poll()
  await f.drain()
  Object.assign(f.state, { answer: 'status', answerStatus: 503 })
  const before = f.played.length
  await f.say(name + '이랑 일정 검색 둘 다 어떻게 됐어?')
  await f.drain()
  const heard = f.played.slice(before).join(' ')
  assert.ok(heard.includes(result), heard)
  assert.match(heard, /일정은 세 개야/)
})

test('voice_plural_receipts_and_current_job_are_answered_without_restarting_work', async t => {
  const f = await room(t)
  await f.nameFirst('오비서한테 회의록 찾아달라고 해 줘', '회의록 검색')
  await f.nameFirst('서고지기한테 일정 찾아달라고 해 줘', '일정 검색')
  f.settle(f.state.handoffs[0])
  f.settle(f.state.handoffs[1])
  Object.assign(f.state, { answer: 'status', answerStatus: 503 })
  let before = f.played.length
  await f.say('둘 다 어떻게 됐어?')
  await f.drain()
  assert.match(f.played.slice(before).join(' '), /회의록을 아직 찾아보는 중이야.*일정을 아직 찾아보는 중이야/s)
  f.settle(f.state.handoffs[0], '회의록은 두 개야.')
  f.settle(f.state.handoffs[1], '일정은 세 개야.')
  before = f.played.length
  await f.say('둘 다 어떻게 됐어?')
  await f.drain()
  assert.match(f.played.slice(before).join(' '), /회의록은 두 개야.*일정은 세 개야/s)
  before = f.played.length
  await f.poll()
  await f.drain()
  assert.doesNotMatch(f.played.slice(before).join(' '), /회의록은 두 개야|일정은 세 개야/)
  for (const question of ['맡긴 거 전부 어떻게 됐어?', '그럼 둘 다 어떻게 됐어?', '방금 맡긴 거 모두 어떻게 됐어?', '지금까지 나온 결과 전부 어떻게 됐어?', '그럼 회의록 검색이랑 일정 검색 둘 다 어떻게 됐어?']) {
    before = f.played.length
    await f.say(question)
    await f.drain()
    assert.match(f.played.slice(before).join(' '), /회의록은 두 개야.*일정은 세 개야/s, question)
  }
  for (const question of ['배송 조회, 환불 조회 둘 다 어떻게 됐어?', '배송 조회와환불 조회 둘 다 어떻게 됐어?', '배송 조회 모두 결과 알려 줘']) {
    before = f.played.length
    await f.say(question)
    await f.drain()
    assert.equal(f.played.at(-1), '어떤 일이야? 일 이름을 말해 줘.', question)
    assert.doesNotMatch(f.played.slice(before).join(' '), /회의록은 두 개야|일정은 세 개야/)
  }
  Object.assign(f.state, { answer: 'chat' })
  before = f.played.length
  await f.say('모두 결과 알려 줘')
  await f.drain()
  assert.match(f.played.slice(before).join(' '), /회의록은 두 개야.*일정은 세 개야/s)
  Object.assign(f.state, { answer: 'research', answerStatus: 0 })
  await f.nameFirst('오비서한테 날씨 찾아달라고 해 줘', '날씨 검색')
  f.settle(f.state.handoffs[2])
  Object.assign(f.state, { answer: 'status', answerStatus: 503 })
  before = f.played.length
  await f.say('지금 뭐 하고 있어?')
  await f.drain()
  assert.equal(f.played.at(-1), '오비서가 날씨를 아직 찾아보는 중이야.')
  assert.doesNotMatch(f.played.slice(before).join(' '), /회의록은 두 개야|일정은 세 개야/)
  before = f.played.length
  await f.say('모두 결과 알려 줘')
  await f.drain()
  assert.match(f.played.slice(before).join(' '), /회의록은 두 개야.*일정은 세 개야.*날씨를 아직 찾아보는 중이야/s)
  before = f.played.length
  await f.say('회의록 검색 일정 검색 둘 다 어떻게 됐어?')
  await f.drain()
  assert.match(f.played.slice(before).join(' '), /회의록은 두 개야.*일정은 세 개야/s)
  assert.doesNotMatch(f.played.slice(before).join(' '), /날씨/)
  before = f.played.length
  await f.say('회의록 검색과 배송 조회 모두 결과 알려 줘')
  await f.drain()
  assert.equal(f.played.at(-1), '어떤 일이야? 일 이름을 말해 줘.')
  assert.doesNotMatch(f.played.slice(before).join(' '), /회의록은 두 개야|일정은 세 개야|날씨/)
  f.settle({ ...f.state.handoffs[2], to: 'archive' }, '다른 담당 결과야.')
  before = f.played.length
  await f.say('모두 결과 알려 줘')
  await f.drain()
  assert.match(f.played.slice(before).join(' '), /날씨를 찾아보는 일은.*진행 여부는 아직 몰라/s)
  assert.doesNotMatch(f.played.slice(before).join(' '), /다른 담당 결과야/)
  before = f.played.length
  await f.say('둘 다 어떻게 됐어?')
  await f.drain()
  assert.equal(f.played.at(-1), '어떤 일이야? 일 이름을 말해 줘.')
  assert.doesNotMatch(f.played.slice(before).join(' '), /회의록은 두 개야|일정은 세 개야/)
  assert.deepEqual([f.state.handoffs.length, f.state.approvals, f.cancels], [3, 0, []])
  Object.assign(f.state, { answer: 'chat', answerStatus: 0, reply: '오늘은 금요일이야.' })
  await f.say('모두가 결과를 같은 방식으로 받아들이는 건 왜일까?')
  assert.equal(f.state.asked.at(-1), '모두가 결과를 같은 방식으로 받아들이는 건 왜일까?')
  assert.equal(f.played.at(-1), f.state.reply)
  assert.ok(f.state.contexts.at(-1)?.tasks.every(task => !task.result))
  f.settle(f.state.handoffs[2], '날씨는 맑아.')
  f.state.answer = 'research'
  for (const subject of ['뉴스', '파일', '문서', '저장소', '프로젝트']) {
    await f.nameFirst('오비서한테 ' + subject + ' 찾아달라고 해 줘', subject + ' 검색')
    f.settle(f.state.handoffs.at(-1)!, subject + ' 결과는 ' + '가나다'.repeat(120) + '야.')
  }
  Object.assign(f.state, { answer: 'status', answerStatus: 503 })
  before = f.spoken.length
  await f.say('모두 결과 알려 줘')
  await f.drain()
  const batches = f.spoken.slice(before)
  assert.ok(batches.length > 1)
  for (const subject of ['뉴스', '파일', '문서', '저장소', '프로젝트'])
    assert.ok(batches.join(' ').includes(subject + ' 결과는 '))
  assert.equal(f.state.handoffs.length, 8)
  await f.leave()
  await setImmediate()
})

test('voice_followup_about_a_heard_result_reaches_the_answer_model', async t => {
  const f = await room(t), plain = '같은 파일이 두 벌 있다는 뜻이야.'
  await f.nameFirst('오비서한테 보고서 찾아달라고 해 줘', '보고서 검색')
  f.settle(f.state.handoffs[0], '보고서는 두 개야.')
  await f.poll()
  await f.drain()
  f.state.reply = plain
  for (const [answer, question] of [['chat', '그 결과를 더 쉽게 설명해 줘'], ['chat', '어제 야구 결과 알아?'], ['status', '보고서 검색 결과 자세히 말해 줘']] as const) {
    f.state.answer = answer
    await f.say(question)
    await f.drain()
    assert.equal(f.state.contexts.at(-1)?.request, question)
    assert.equal(f.state.contexts.at(-1)?.tasks[0]?.result, '보고서는 두 개야.')
    assert.equal(f.played.at(-1), plain)
  }
})

test('voice_chat_uses_the_ready_receipt_before_the_next_poll', async t => {
  const f = await room(t), result = '회의록은 두 개야.'
  await f.nameFirst('오비서한테 회의록 찾아달라고 해 줘', '회의록 검색')
  f.settle(f.state.handoffs[0])
  await f.poll()
  Object.assign(f.state, { answer: 'chat', receiptDown: true })
  f.state.compose = tasks => tasks[0]?.result ?? (tasks[0]?.unconfirmed ? '지금은 확인 못 했어.' : '아직 하는 중이야.')
  await f.say('회의록 검색 결과 나왔어?')
  await f.drain()
  assert.equal(f.played.at(-1), '지금은 확인 못 했어.')
  const gate = Promise.withResolvers<void>()
  Object.assign(f.state, { receiptDown: false, classificationWait: gate.promise })
  f.settle(f.state.handoffs[0], result)
  await f.say('회의록 검색 결과 나왔어?')
  gate.resolve()
  await setImmediate()
  await f.drain()
  assert.equal(f.played.at(-1), result)
})

test('voice_chat_keeps_known_progress_of_jobs_it_did_not_look_up', async t => {
  const f = await room(t)
  for (const [index, name] of ['회의록 검색', '일정 검색'].entries()) {
    await f.nameFirst(`오비서한테 ${name.split(' ')[0]} 찾아달라고 해 줘`, name)
    f.settle(f.state.handoffs[index])
  }
  await f.poll()
  f.state.answer = 'chat'
  await f.say('오늘은 무슨 요일이야?')
  assert.deepEqual(f.state.contexts.at(-1)?.tasks.map(task => [task.state, task.unconfirmed]), [['running', undefined], ['running', undefined]])
})

test('voice_first_job_still_answers_after_twenty_more_requests', async t => {
  const f = await room(t), result = '보관함에서 은빛 상자를 찾았어.'
  await f.nameFirst('오비서한테 옛 회의록 찾아달라고 해 줘', '회의록 검색')
  f.settle(f.state.handoffs[0], result)
  await f.poll()
  await f.drain()
  f.state.taskName = ''
  for (let i = 0; i < 21; i++) {
    await f.say('오비서한테 내일 날씨 찾아달라고 해 줘')
    await f.drain()
  }
  const last = f.state.handoffs.at(-1)!
  f.settle(last)
  await f.poll()
  f.state.answer = 'status'
  f.state.compose = tasks => tasks.find(task => task.name === '회의록 검색')?.result ?? '진행 중이야.'
  await f.say('첫 번째 회의록 검색은 어떻게 됐어?')
  await f.drain()
  assert.match(f.played.at(-1)!, new RegExp(result))
  assert.equal(f.state.handoffs.length, 22)
  assert.equal(f.played.filter(text => text.includes(result)).length, 2)
  await f.say('마지막 일은 어떻게 됐어?')
  await f.drain()
  assert.match(f.played.at(-1)!, /날씨를 아직 찾아보는 중/)
  await f.say('어떻게 됐어?')
  await f.drain()
  assert.equal(f.played.at(-1), '어떤 일이야? 일 이름을 말해 줘.')
})

test('voice_status_that_discovers_completion_reads_the_result_once_across_polls', async t => {
  const f = await room(t)
  await f.nameFirst('오비서한테 회의록 찾아달라고 해 줘', '회의록 검색')
  f.settle(f.state.handoffs[0], '회의록은 두 개야.')
  f.state.answer = 'status'
  f.state.compose = tasks => tasks[0]?.result ?? '몰라.'
  await f.say('어디까지 됐어?')
  assert.match(f.played.at(-1)!, /회의록은 두 개야/)
  await f.drain()
  await f.poll()
  await f.drain()
  assert.equal(f.played.filter(text => text.includes('회의록은 두 개야.')).length, 1)
})

test('voice_status_uses_the_delegated_receipt_before_the_next_poll_even_without_an_answer_model', async t => {
  const f = await room(t)
  await f.nameFirst('오비서한테 산책길 이름을 지어 달라고 해 줘', '산책길 이름 생성')
  f.settle(f.state.handoffs[0])
  Object.assign(f.state, { answer: 'status', answerStatus: 503 })
  await f.say('방금 맡긴 일 아직 하고 있어?')
  assert.equal(f.played.at(-1), '오비서가 산책길 이름을 아직 만드는 중이야.')
  f.state.receiptDown = true
  await f.say('지금은 어때?')
  assert.match(f.played.at(-1)!, /진행 여부는 아직 몰라/)
  const slow = Promise.withResolvers<void>()
  Object.assign(f.state, { receiptDown: false, receiptWait: slow.promise })
  const before = f.played.length
  await f.say('이젠 됐어?')
  slow.resolve()
  assert.match(f.played[before] ?? '', /진행 여부는 아직 몰라/)
})

test('voice_named_requests_reach_the_worker_with_joined_verbs', async t => {
  const f = await room(t)
  const requests = ['시켜줘', '시켜서 회의록 찾아줘', '시켜 줘', '한테 시켜줘', '물어봐줘', '맡겨줘', '해달라고해']
  for (const request of requests) {
    await f.say('오비서 ' + request)
    await f.drain()
  }
  assert.deepEqual(f.state.handoffs.map(job => job.to), requests.map(() => 'helper'))
})

test('voice_unclear_agent_name_is_asked_once_and_nothing_is_sent_until_it_is_resolved', async t => {
  const f = await room(t)
  f.state.agents.push({ id: 'helper-two', name: '오비서' })
  await f.say('오비서한테 회의록 찾아달라고 해 줘')
  await f.drain()
  assert.match(f.played.at(-1)!, /오비서\(helper\), 오비서\(helper-two\) 중에 누구한테 맡길까\?$/)
  Object.assign(f.state, { answer: 'status', answerStatus: 500 })
  await f.say('그 일 어떻게 됐어?')
  await f.drain()
  assert.match(f.played.at(-1)!, /^회의록을 찾아보는 일은 맡기지 못했어/)
  Object.assign(f.state, { answer: 'chat', answerStatus: 0 })
  await f.say('아무나')
  await f.say('헬퍼 투')
  Object.assign(f.state, { answer: 'research', route: 'unlisted' })
  for (const text of ['홍길동한테 지난주 회의록 찾아달라고 해 줘', '홍길동, 회의록 찾아 줘']) {
    await f.say(text)
    await f.drain()
    assert.match(f.played.at(-1)!, /누구한테 맡길까\?/)
    assert.deepEqual([f.state.handoffs, f.commands()], [[], []])
  }
  Object.assign(f.state, { answer: 'chat', agentsDown: true })
  await f.say('서고지기')
  f.state.agentsDown = false
  await f.say('서고지기 이름이 좋네')
  assert.deepEqual([f.state.handoffs, f.commands()], [[], []])
  f.state.answer = 'research'
  for (const answer of ['서고지기 말고', '서고지기는 요즘 뭐 해?']) {
    await f.say('홍길동한테 회의록 조사 맡겨 줘')
    f.state.answer = 'chat'
    await f.say(answer)
    f.state.answer = 'research'
  }
  const slow = Promise.withResolvers<void>()
  Object.assign(f.state, { answer: 'chat', replyWait: slow.promise })
  await f.say('오늘 할 일을 정리하자')
  f.state.answer = 'research'
  await f.say('홍길동한테 회의록 조사 맡겨 줘', owner, true)
  await f.drain()
  assert.match(f.played.at(-1)!, /누구한테 맡길까\?/)
  slow.resolve()
  await setImmediate()
  await f.drain()
  assert.deepEqual([f.played.at(-1), f.state.handoffs, f.commands()], [f.state.reply, [], []])
  f.state.answer = 'chat'
  await f.say('서고지기')
  assert.deepEqual(f.state.handoffs.map(job => job.to), ['archive'])
  assert.match(f.state.handoffs[0].prompt, /회의록 조사 맡겨 줘/)
  f.settle(f.state.handoffs[0], '서고에 있는 회의록이야.')
  await f.drain()
  await f.poll()
  await f.drain()
  assert.equal(f.played.filter(text => text.includes('서고에 있는 회의록이야.')).length, 1)
  Object.assign(f.state, { answer: 'research', route: 'agent' })
  await f.say('김서고지기한테 온 글 찾아줘')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(job => job.to), ['archive', 'agent'])
  assert.match(f.played.at(-1)!, /^그 일을 내가 찾아볼게\.$/)
})

test('voice_change_request_picks_the_worker_before_asking_for_approval', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'work', route: 'unlisted' })
  await f.say('홍길동한테 초안을 지우라고 해 줘')
  await f.drain()
  assert.equal(f.state.approvals, 0)
  assert.match(f.played.at(-1)!, /누구한테 맡길까\?/)
  f.state.answer = 'chat'
  await f.say('오비서')
  assert.equal(f.state.approvals, 1)
  assert.equal(f.state.handoffs.length, 0)
  const d = f.state.decision
  assert.match(String(d.title), /오비서에게 맡길까요\?/)
  assert.deepEqual([d.agent_id, d.target.channel_id], ['helper', helperChannel])
  assert.ok(d.context.endsWith('홍길동한테 초안을 지우라고 해 줘'))
  Object.assign(f.state, { answer: 'work', route: '', handoffStatus: 503 })
  await f.say('홍길동한테 사본을 지우라고 해 줘')
  await f.drain()
  assert.equal(f.state.approvals, 1)
  assert.match(f.played.at(-1)!, /누구한테 맡길까\?/)
})

test('voice_nameless_request_goes_to_a_sure_specialist_and_otherwise_stays_with_the_bound_agent', async t => {
  const f = await room(t)
  f.state.route = 'helper'
  await f.say('지난주 회의록을 찾아 줘')
  assert.deepEqual([f.state.handoffs.map(job => job.to), f.commands()], [['helper'], []])
  await f.drain()
  assert.match(f.played.at(-1)!, /^오비서한테 .*달라고 했어\.$/)
  assert.deepEqual(f.state.routed, ['지난주 회의록을 찾아 줘'])
  for (const route of ['agent', 'undecided']) {
    f.state.route = route
    await f.say('내일 비가 오는지 조사해 줘')
    await f.drain()
    assert.equal(f.played.at(-1), '그 일을 내가 알아볼게.')
  }
  assert.deepEqual([f.state.handoffs.map(job => job.to), f.posts], [['helper', 'agent', 'agent'], []])
  f.state.answer = 'chat'
  await f.say('누가 맡았어?')
  assert.deepEqual(f.state.contexts.at(-1)!.tasks.map(task => task.to), ['오비서', '나', '나'])
  assert.equal(f.state.routed.length, 3)
})

test('voice_refused_or_unanswered_handoff_is_never_claimed', async t => {
  for (const status of [422, 503]) {
    const f = await room(t)
    f.state.handoffStatus = status
    await f.say('오비서한테 회의록 찾아달라고 해 줘')
    await f.drain()
    assert.equal(f.state.handoffs.length, 1)
    assert.ok(!f.played.some(text => text.includes('달라고 했어')))
    assert.match(f.played.at(-1)!, status === 422 ? /시작하지 못했어/ : /확인 못 했어/)
    f.state.answer = 'chat'
    assert.equal(f.state.failures, status === 422 ? 0 : 1)
    f.state.reply = '맡기겠어. 맡겼어. 기다려 줘.'
    await f.say('그 일 시작했어?')
    await f.drain()
    assert.ok(!f.spoken.some(s => /맡기겠어|맡겼어/.test(s)))
    assert.match(f.played.at(-1)!, status === 422 ? /거절/ : /확인 못 했어/)
    f.state.reply = '회의록을 내가 찾아볼게.'
    await f.say('이제 어떡하지?')
    await f.drain()
    assert.equal(f.state.asked.at(-1), '이제 어떡하지?')
    assert.ok(!f.spoken.includes(f.state.reply))
    if (status === 422) {
      Object.assign(f.state, { answer: 'research', handoffStatus: 200 })
      await f.say('보고서 찾아줘')
      await f.say('날씨 찾아줘')
      await f.drain()
      await f.leave()
      await f.restart()
      await f.say('오비서한테 일정 찾아달라고 해 줘')
      await f.drain()
      assert.equal(f.played.filter(text => /달라고 했어|내가 .+게\./.test(text)).length, 3)
    }
    await f.leave()
    t.mock.timers.reset()
  }
})

test('voice_work_behind_a_running_worker_is_kept_and_sent_once', async t => {
  const f = await room(t)
  f.state.foreground = true
  await f.say('보고서 찾아줘')
  f.state.foreground = false
  await f.say('날씨 찾아줘')
  await f.drain()
  assert.match(f.played.at(-1)!, /아직 접수되지 않았어/)
  const rounds = async () => { for (let i = 0; i < 4; i++) { await f.poll(); await f.drain() } }
  await rounds()
  assert.equal(f.state.handoffs.filter(job => !job.refused).length, 1)
  f.settle(f.commands()[0], '보고서야.')
  await f.poll()
  await f.drain()
  f.state.workerRuns = false
  await rounds()
  const sent = f.state.handoffs.filter(job => !job.refused)
  assert.deepEqual(sent.map(job => job.prompt.split('\n').at(-1)), ['보고서 찾아줘', '날씨 찾아줘'])
  assert.deepEqual(f.state.naming, sent.map(job => ({ request: job.routing_prompt })))
  assert.deepEqual([...new Set(f.state.handoffs.map(job => job.origin_id))], sent.map(job => job.origin_id))
  assert.equal(f.played.filter(text => /내가 .+게\./.test(text)).length, 2)
})

test('voice_work_still_kept_when_the_call_ends_is_reported', async t => {
  const f = await room(t)
  f.state.workerRuns = true
  await f.say('날씨 찾아줘')
  for (let i = 0; i < 3; i++) { await f.drain(); await f.poll() }
  assert.equal(f.played.filter(text => text.includes('아직 접수되지 않았어')).length, 1)
  await f.leave()
  const cards: string[] = []
  const card = async (_room: string, _ref: string, title: string, text: string) => { cards.push(title + ' ' + text); return snow(73) }
  for (let i = 0; i < 2; i++) await leftover(f.db, async <T>() => ({ agents: f.state.agents }) as T, 'none', 'agent', card, { owner, channel })
  assert.equal(cards.length, 1)
  assert.doesNotMatch(cards[0], /auto/)
  assert.match(cards[0], /날씨 검색[^]*통화가 끝나서 보내지 않았어/)
})

test('voice_keeps_one_requester_key_through_lost_replies_races_and_another_room', async t => {
  const f = await room(t)
  f.state.lost = true
  await f.say('보고서 찾아줘')
  f.state.lost = false
  await f.leave()
  await f.restart()
  await f.say('오비서한테 일정 찾아달라고 해 줘')
  const gate = Promise.withResolvers<void>()
  f.state.posting = gate.promise
  f.state.answer = 'research'
  await f.drain()
  await f.say('전시 일정을 찾아줘')
  await f.say('날씨 찾아줘')
  gate.resolve()
  await f.leave()
  await f.restart(parent)
  await f.say('뉴스 찾아줘')
  assert.deepEqual(f.state.handoffs.map(job => job.refused), [false, false, false, false, false])
  assert.equal(f.state.handoffs.at(-1)!.requester_channel_id, parent)
  const keys = f.state.handoffs.map(job => job.requester_key)
  assert.ok(keys[0] && new Set(keys).size === 1)
})

test('voice_stop_also_closes_kept_work', async t => {
  for (const mode of ['behind own work', 'behind other work', 'being sent again']) {
    const f = await room(t)
    f.state.foreground = mode === 'behind own work'
    f.state.workerRuns = !f.state.foreground
    if (f.state.foreground) await f.say('보고서 찾아줘')
    f.state.foreground = false
    await f.say('오비서한테 초안을 찾아 달라고 해 줘')
    await f.drain()
    assert.match(f.played.at(-1)!, /아직 접수되지 않았어/, mode)
    const gate = Promise.withResolvers<void>()
    if (mode === 'being sent again') f.state.posting = gate.promise
    const again = mode === 'being sent again' && f.poll()
    await setImmediate()
    f.state.answer = 'stop'
    await f.say('멈춰')
    gate.resolve()
    await again
    await f.drain()
    assert.equal(f.played.filter(text => /기다리던 일은 보내지 않고 닫았어/.test(text)).length, 1, mode)
    f.state.workerRuns = false
    for (let i = 0; i < 3; i++) { await f.poll(); await f.drain() }
    assert.deepEqual(f.state.handoffs.filter(job => job.to === 'helper' && !job.refused), [], mode)
    await f.leave()
    t.mock.timers.reset()
  }
})

test('voice_stop_reaches_work_that_is_on_its_way', async t => {
  for (const [at, to, heard] of [['listing', 'agent', /기다리던 일은 보내지 않고 닫았어/],
    ['posting', 'agent', /작업이 멈췄는지 확인 못 했어/], ['posting', 'helper', /오비서한테 맡긴 일을 멈춰 달라고 했어/], ['posting', 'agent', undefined]] as const) await t.test([at, to, heard ? '' : 'then leaves'].join(' '), async t => {
    const f = await room(t), gate = Promise.withResolvers<void>()
    f.state[at] = gate.promise
    const sending = f.say(to === 'helper' ? '오비서한테 초안을 찾아 달라고 해 줘' : '보고서 찾아줘')
    await setImmediate()
    f.state.answer = 'stop'
    f.played.length = 0
    await f.say('멈춰')
    const leaving = heard ? undefined : f.leave()
    gate.resolve()
    await Promise.all([sending, leaving])
    for (let i = 0; i < 3; i++) { await f.poll(); await f.drain() }
    const sent = f.state.handoffs.filter(job => !job.refused), [, thread, id] = sent[0]?.turn_id.split(':') ?? []
    assert.equal(sent.length, at === 'posting' ? 1 : 0)
    assert.deepEqual(f.cancels, at === 'posting' && to === 'agent' ? [{ thread, expected_message_id: id }] : [])
    assert.deepEqual(f.state.stops, at === 'posting' && to === 'helper' ? ['delegation:' + sent[0].origin_id] : [])
    if (heard) assert.equal(f.played.filter(text => heard.test(text)).length, 1, String(f.played))
    if (at === 'posting') assert.ok(!f.played.includes(absent))
  })
  await t.test('a decision post still being written, then a lost reply', async t => {
    const f = await room(t), gate = Promise.withResolvers<void>()
    Object.assign(f.state, { answer: 'work', posting: gate.promise })
    const asking = f.say('오비서한테 초안을 지우라고 해 줘')
    await setImmediate()
    f.state.answer = 'stop'
    await f.say('멈춰')
    gate.resolve()
    await asking
    await setImmediate()
    await f.drain()
    assert.equal(f.closed.length, 1)
    assert.ok(!f.played.some(text => text.includes('보내지 않고')))
    Object.assign(f.state, { answer: 'research', handoffStatus: 503, unstoppable: true })
    await f.say('날씨 찾아줘')
    f.state.answer = 'stop'
    await f.say('멈춰')
    await f.drain()
    assert.match(f.played.at(-1)!, /멈췄는지 확인 못 했어/)
  })
})
test('voice_unanswered_send_does_not_hold_back_kept_work', async t => {
  const f = await room(t)
  Object.assign(f.state, { workerRuns: true, handoffStatus: 503 })
  await f.say('보고서 찾아줘')
  f.state.handoffStatus = 200
  await f.say('날씨 찾아줘')
  f.state.workerRuns = false
  for (let i = 0; i < 2; i++) { await f.drain(); await f.poll() }
  assert.deepEqual(f.state.handoffs.filter(job => !job.refused).map(job => job.prompt.split('\n').at(-1)), ['날씨 찾아줘'])
})

test('voice_leaving_waits_for_the_send_in_progress', async t => {
  const f = await room(t), gate = Promise.withResolvers<void>()
  f.state.posting = gate.promise
  await f.say('날씨 찾아줘')
  const left = f.leave().then(() => f.db.prepare('SELECT state FROM voice_requests').get()?.state)
  for (let i = 0; i < 5; i++) await setImmediate()
  assert.equal(await Promise.race([left, setImmediate('waiting')]), 'waiting')
  gate.resolve()
  assert.equal(await left, 'accepted')
})

test('voice_call_names_route_once_and_keep_the_original_request', async t => {
  const f = await room(t)
  Object.assign(f.state.agents[1], { peer_keywords: ['바다', '호칭:구름솔', '호칭:달모래'] })
  Object.assign(f.state.agents[2], { peer_keywords: ['호칭:달모래'] })
  await f.say('구름솔한테 종이배 자료 찾아 줘')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['helper'])
  await f.say('달모래한테 나뭇잎 자료 찾아 줘')
  await f.drain()
  assert.match(f.played.at(-1)!, /중에 누구/)
  Object.assign(f.state, { answer: 'side_talk', confidence: 1 })
  await f.say('구름솔')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['helper', 'helper'])
  assert.ok(f.state.handoffs[1].prompt.endsWith('달모래한테 나뭇잎 자료 찾아 줘'))
  assert.match(f.played.at(-1)!, /달라고 했어/)
})

test('voice_unlisted_reply_retries_once_then_closes_without_false_receipts', async t => {
  const f = await room(t)
  Object.assign(f.state.agents[2], { peer_keywords: ['호칭:별연못'] })
  async function start() {
    Object.assign(f.state, { answer: 'research', route: 'unlisted' })
    await f.say('먼구름한테 종이배 찾아 줘')
    await f.drain()
    assert.match(f.played.at(-1)!, /누구한테/)
    Object.assign(f.state, { answer: 'chat', reply: '응. 이제 맡길게. 이미 맡겼어.' })
  }
  await start()
  await f.say('흰바람')
  await f.drain()
  assert.match(f.played.at(-1)!, /다시/)
  await f.say('먼바람')
  await f.drain()
  assert.match(f.played.at(-1)!, /보내지 않았어/)
  await start()
  await f.say('그만둬')
  await f.drain()
  assert.match(f.played.at(-1)!, /취소/)
  await start()
  await f.say('비가 왜 올까?')
  await f.drain()
  assert.ok(f.played.some(s => s.includes('앞 요청')))
  assert.ok(!f.spoken.some(s => /맡길게|맡겼어/.test(s)))
  assert.equal(f.state.handoffs.length, 0)
  await start()
  await f.say('별연못')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['archive'])
  assert.equal(f.state.failures, 0)
})

test('voice_asking_does_not_send_after_rejoining', async t => {
  const f = await room(t)
  f.state.route = 'unlisted'
  await f.say('먼구름한테 종이배 찾아 줘')
  await f.drain()
  await f.leave()
  await f.restart()
  f.state.answer = 'chat'
  await f.say('archive')
  await f.poll()
  assert.deepEqual(f.state.handoffs, [])
})

test('voice_cancelled_reply_does_not_borrow_the_next_sound', async t => {
  const f = await room(t)
  f.state.answer = 'chat'
  await f.say('종이배 만드는 법')
  t.mock.timers.tick(12000)
  await f.say('한 문장으로 알려 줘', owner, true)
  await f.drain()
  const { answerLatency } = await import('../src/record.ts')
  const rows = f.db.prepare('SELECT sound_ms,audio,reason FROM voice_answers ORDER BY rowid').all()
  const timing = answerLatency(rows)
  assert.equal(timing.reasons.cancelled, 1)
  assert.equal(timing.count, 1)
  assert.equal(timing.p95Ms, rows[1].sound_ms)
  assert.ok(timing.p95Ms! < 12000)
})

test('voice_asking_survives_a_changing_conversation_without_a_failure', async t => {
  const f = await room(t)
  f.state.route = 'unlisted'
  await f.say('먼구름한테 종이배 찾아 줘')
  await f.drain()
  f.state.answer = 'chat'
  f.state.duringClassification = () => f.heard('다른 결과가 도착했어.', 'result')
  await f.say('archive')
  await f.drain()
  assert.equal(f.state.failures, 0)
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['archive'])
  await f.say('다른 얘기 하자')
  assert.equal(f.state.failures, 0)
})

test('voice_review_preserves_advice_and_confirmed_assignments', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', reply: '안건을 정하고 순서대로 진행할 수 있어.' })
  await f.say('회의는 어떻게 하지?')
  await f.drain()
  assert.equal(f.played.at(-1), f.state.reply)
  f.state.answer = 'research'
  await f.say('helper한테 회의록 찾아 줘')
  await f.say('archive한테 일정 찾아 줘')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['helper', 'archive'])
  Object.assign(f.state, { answer: 'chat', reply: '회의록은 helper한테 맡겼고 일정은 archive한테 맡겼어.' })
  await f.say('누가 맡았어?')
  await f.drain()
  assert.equal(f.played.at(-1), f.state.reply)
  f.settle(f.state.handoffs[0], '회의록 두 건을 찾았어.')
  await f.poll()
  await f.drain()
  f.state.reply = 'helper한테 맡긴 회의록 검색 결과는 두 건이야.'
  await f.say('회의록 결과를 설명해 줘')
  await f.drain()
  assert.equal(f.played.at(-1), f.state.reply)
})

test('voice_review_checks_the_whole_reply_before_playing_a_promise', async t => {
  const f = await room(t)
  Object.assign(f.state, { answer: 'chat', reply: '응, 걱정 마. 바로 맡길게. 금방 끝날 거야.' })
  await f.say('종이배는 어떻게 됐어?')
  await f.drain()
  assert.deepEqual(f.played, ['지금 확인된 작업은 없어.'])
})

test('voice_review_retries_a_phrase_then_accepts_a_polite_name', async t => {
  const f = await room(t)
  Object.assign(f.state.agents[2], { peer_keywords: ['호칭:달연못'] })
  f.state.route = 'unlisted'
  const request = '먼구름한테 종이배 찾아 줘'
  await f.say(request)
  await f.say('흰바람한테 맡겨 줘')
  await f.drain()
  assert.match(f.played.at(-1)!, /다시/)
  f.state.answer = 'chat'
  await f.say('그럼, 달연못한테 맡겨 주세요.')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['archive'])
  assert.ok(f.state.handoffs[0].prompt.endsWith(request))
})

test('voice_review_keeps_the_question_through_side_talk_and_a_pause', async t => {
  const f = await room(t)
  f.state.route = 'unlisted'
  await f.say('먼구름한테 종이배 찾아 줘')
  await f.drain()
  const before = [...f.played]
  Object.assign(f.state, { answer: 'side_talk', confidence: 1 })
  await f.say('저쪽 문 좀 닫아 줘.')
  await f.drain()
  assert.deepEqual(f.played, before)
  f.state.answer = 'chat'
  await f.say('잠깐, 누구더라')
  await f.drain()
  assert.deepEqual(f.played, before)
  await f.say('응, archive가 해 줘')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['archive'])
})

test('voice_mixed_history_keeps_confirmed_assignees_after_cancellation', async t => {
  const f = await room(t)
  f.state.route = 'unlisted'
  await f.say('먼구름한테 종이배 찾아 줘')
  await f.say('취소')
  f.state.route = ''
  await f.say('helper한테 회의록 찾아 줘')
  await f.say('archive한테 일정 찾아 줘')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['helper', 'archive'])
  Object.assign(f.state, { answer: 'chat', reply: '회의록은 helper한테 맡겼고 일정은 archive한테 맡겼어.' })
  await f.say('누가 맡았어?')
  await f.drain()
  assert.match(f.played.at(-1)!, /회의록.*오비서/)
  assert.match(f.played.at(-1)!, /일정.*서고지기/)
})

test('voice_mixed_history_does_not_claim_both_requests_were_accepted', async t => {
  const f = await room(t)
  await f.say('helper한테 회의록 찾아 줘')
  f.state.handoffStatus = 422
  await f.say('archive한테 일정 찾아 줘')
  await f.drain()
  Object.assign(f.state, { answer: 'chat', reply: '둘 다 맡겼어.' })
  await f.say('누가 맡았어?')
  await f.drain()
  const answer = f.played.at(-1)!
  assert.doesNotMatch(answer, /둘 다 맡겼어/)
  assert.match(answer, /회의록.*오비서/)
  assert.match(answer, /일정.*맡기지 못했어/)
})

test('voice_mixed_history_preserves_mail_answers_after_cancellation', async t => {
  const f = await room(t)
  f.state.route = 'unlisted'
  await f.say('먼구름한테 종이배 찾아 줘')
  await f.say('취소')
  f.state.route = ''
  await f.say('archive한테 일정 찾아 줘')
  await f.drain()
  f.settle(f.state.handoffs[0], '안내 메일은 어제 보냈어.')
  await f.poll()
  await f.drain()
  Object.assign(f.state, { answer: 'chat', reply: '응, 안내 메일은 어제 보냈어.' })
  await f.say('안내 메일은 나갔대?')
  await f.drain()
  assert.equal(f.played.at(-1), f.state.reply)
})

test('voice_mixed_history_names_the_pending_request', async t => {
  const f = await room(t)
  await f.say('helper한테 회의록 찾아 줘')
  f.state.handoffStatus = 503
  await f.say('archive한테 일정 찾아 줘')
  await f.drain()
  Object.assign(f.state, { answer: 'chat', reply: '둘 다 맡겼어.' })
  await f.say('누가 맡았어?')
  await f.drain()
  assert.match(f.played.at(-1)!, /회의록.*오비서.*일정.*접수를 확인/)
})

test('voice_mixed_history_keeps_a_later_refusal', async t => {
  const f = await room(t)
  await f.say('helper한테 회의록 찾아 줘')
  await f.drain()
  f.settle(f.state.handoffs[0], '회의록 두 건을 찾았어.')
  await f.poll()
  await f.drain()
  f.state.handoffStatus = 422
  await f.say('archive한테 회의록 찾아 줘')
  await f.drain()
  f.state.answer = 'chat'
  f.state.compose = tasks => tasks.some(task => task.state === 'failed') ? '거절됐어.' : '끝났어.'
  await f.say('회의록 왜 못 했어?')
  await f.drain()
  assert.match(f.played.at(-1)!, /거절/)
  f.state.answer = 'status'
  await f.say('회의록 어떻게 됐어?')
  await f.drain()
  assert.match(f.played.at(-1)!, /어떤 일/)
})

test('voice_mixed_history_explains_the_completed_retry_after_refusal', async t => {
  const f = await room(t)
  f.state.handoffStatus = 422
  await f.say('helper한테 회의록 찾아 줘')
  f.state.handoffStatus = 200
  await f.say('archive한테 회의록 찾아 줘')
  await f.drain()
  f.settle(f.state.handoffs[1], '회의록 두 건을 찾았어.')
  await f.poll()
  await f.drain()
  f.state.answer = 'chat'
  f.state.compose = tasks => 'archive한테 맡긴 결과야. ' + tasks.find(task => task.state === 'done')?.result
  for (const question of ['회의록 결과를 설명해 줘', '회의록 검색 결과를 설명해 줘', '회의록 내용을 설명해 줘']) {
    await f.say(question)
    await f.drain()
    assert.equal(f.played.at(-1), 'archive한테 맡긴 결과야. 회의록 두 건을 찾았어.', question)
  }
  await f.say('회의록 검색 1번 결과를 설명해 줘')
  await f.drain()
  assert.match(f.played.at(-1)!, /맡기지 못했어/)
  for (const question of ['회의록 검색은 왜 거절됐어?', '오비서한테 맡긴 회의록 검색은 어떻게 됐어?']) {
    await f.say(question)
    await f.drain()
    assert.match(f.played.at(-1)!, /거절/, question)
  }
})

test('voice_interrupting_stop_keeps_the_unsent_notice', async t => {
  const f = await room(t)
  f.state.route = 'unlisted'
  await f.say('먼구름한테 종이배 찾아 줘')
  await f.finishClip()
  await f.progress(2)
  f.state.answer = 'stop'
  await f.say('돌고 있는 작업 멈춰 줘', owner, true)
  await f.drain()
  assert.ok(f.played.some(line => line.includes('앞 요청') && line.includes('보내지 않았어')))
  assert.equal(f.state.handoffs.length, 0)
})

test('voice_recipient_question_preserves_the_retry_for_an_unclear_name', async t => {
  const f = await room(t)
  f.state.route = 'unlisted'
  await f.say('먼구름한테 종이배 찾아 줘')
  f.state.answer = 'chat'
  await f.say('누구야?')
  await f.say('흰바람')
  await f.drain()
  assert.match(f.played.at(-1)!, /다시/)
  await f.say('archive')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['archive'])
})

test('voice_vague_recipient_retries_once_and_only_sends_the_selected_request', async t => {
  const f = await room(t)
  const request = '먼구름한테 종이배 자료 찾아 줘'
  async function ask() {
    Object.assign(f.state, { answer: 'research', route: 'unlisted' })
    await f.say(request)
    await f.drain()
    assert.match(f.played.at(-1)!, /누구한테/)
    f.state.answer = 'chat'
  }
  await ask()
  await f.say('잘하는 사람한테 맡겨 줘')
  await f.drain()
  assert.match(f.played.at(-1)!, /다시/)
  assert.equal(f.state.handoffs.length, 0)
  await f.say('archive')
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['archive'])
  assert.ok(f.state.handoffs[0].prompt.endsWith(request))

  await ask()
  const next = 'helper한테 유리병 자료 찾아 줘'
  Object.assign(f.state, { answer: 'research', route: '' })
  await f.say(next)
  await f.drain()
  assert.deepEqual(f.state.handoffs.map(h => h.to), ['archive', 'helper'])
  assert.ok(f.state.handoffs[1].prompt.endsWith(next))

  await ask()
  await f.say('응')
  await f.say('글쎄, 누가 좋을까')
  await f.drain()
  assert.match(f.played.at(-1)!, /다시/)
  await f.say('음, 그거 잘하는 쪽으로')
  await f.drain()
  assert.match(f.played.at(-1)!, /보내지 않았어/)
  await f.say('archive')
  await f.drain()
  assert.equal(f.state.handoffs.length, 2)

  await ask()
  f.state.answer = 'status'
  await f.say('진행 중인 일은 어디까지 됐어?')
  await f.drain()
  f.state.answer = 'chat'
  await f.say('archive')
  await f.drain()
  assert.equal(f.state.handoffs.length, 2)
})

test('voice_only_routes_to_the_named_worker_when_addressed_and_keeps_external_send_approval', async t => {
  const f = await room(t)
  f.state.agents[1].peer_keywords = ['호칭:연출가', '호칭:별돌']
  f.state.agents[2].peer_keywords = ['호칭:상황판']
  const requests = [['드라마 연출가한테 보낼 편지 초안을 써 줘', 'agent'], ['상황판 보고 숫자가 맞는지 조사해 줘', 'agent'],
    ['드라마 연출가한테 보낼 편지 찾아 줘', 'agent'], ['드라마 연출가한테 온 편지 찾아 줘', 'agent'], ['상황판 보고 마감이라고 전해 줘', 'agent'], ['상황판더러 모레라고 해', 'agent'],
    ['연출가에게 전할 안내문 초안을 작성해 줘', 'agent'], ['연출가한테 일정표 초안 맡겨 줘', 'helper'], ['별돌보고 조사하라고 해', 'helper'],
    ['상황판한테 물어봐 줘', 'archive'], ['드라마 연출가한테 보낼 편지 초안 상황판한테 맡겨 줘', 'archive'], ['상황판 보고 숫자가 맞는지 별돌한테 물어보라고 해', 'helper']]
  for (const [text, route] of requests) {
    f.state.route = route
    await f.say(text)
    await f.drain()
  }
  assert.deepEqual(f.state.handoffs.map(h => h.to), requests.map(([, to]) => to))
  f.state.effect = 'send'
  const external = '별돌한테 고객에게 편지를 보내라고 해'
  await f.say(external)
  await f.drain()
  assert.equal(f.state.decision.agent_id, 'helper')
  assert.equal(f.state.handoffs.length, requests.length)
})

test('voice_resolves_nested_recipients_before_assigning', async t => {
  for (const [text, route] of [
    ['연출한테 현황판 보고 조사하라고 해', 'helper'],
    ['팀장한테 현황판 보고 조사하라고 해', 'agent'],
    ['현황판 보고 팀장보고 조사하라고 해', 'agent'],
    ['물결한테 연출한테 메일 보내라고 해', 'archive'],
  ] as const) await t.test(text, async child => {
    const f = await room(child)
    f.state.agents[1].peer_keywords = ['호칭:연출']
    f.state.agents[2].peer_keywords = ['호칭:현황판', '호칭:물결']
    Object.assign(f.state, { answer: 'work', route })
    await f.say(text)
    await f.drain()
    assert.deepEqual(f.state.routed, [text])
    assert.deepEqual(f.state.handoffs.map(h => h.to), [route])
  })
})

test('voice_recognizes_assignments_across_request_forms_even_on_the_first_turn', async t => {
  const f = await room(t)
  await f.leave()
  const listed = Promise.withResolvers<void>()
  f.state.listing = listed.promise
  f.state.agents[1].peer_keywords = ['호칭:별돌']
  await f.restart()
  const first = '별돌한테 일정표 초안 맡겨 줘'
  await f.say(first)
  listed.resolve()
  await setImmediate()
  await f.drain()
  const requests = ['한테 회의록 부탁해', '에게 맡길게', '께 회의록 찾아봐 줘', '더러 확인시켜 줘',
    '한테 시켜서 회의록 정리해 줘', '한테 조사 맡기고 결과 알려 줘', '한테 회의록 찾아 달라고 말해 줘']
  for (const suffix of requests) {
    if (suffix.includes('달라고')) f.state.answer = 'chat'
    await f.say('별돌' + suffix)
    await f.drain()
  }
  assert.deepEqual(f.state.handoffs.map(h => h.to), [first, ...requests].map(() => 'helper'))
})

test('voice_chat_searches_memory_before_admitting_it_does_not_know', async t => {
  const question = '솔이네 화분 무슨 색이지?', fact = '솔이네 화분은 연두색이야.'
  const found = () => Response.json({ source: 'memento', fragments: [{ content: fact }] })
  const empty = () => Response.json({ source: 'memento', fragments: [] })
  for (const [name, recalled, heard] of [['known', found, fact], ['missing', empty, '기억에서 찾지 못했어.'],
    ['failed', () => new Response(null, { status: 504 }), '지금은 기억을 확인할 수 없어.']] as const) await t.test(name, async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'chat', unknownFact: true, recalled: recalled(), reply: fact })
    await f.say(question)
    await f.drain()
    assert.deepEqual(f.played, [heard])
    assert.deepEqual(f.spoken, [heard])
    assert.deepEqual(f.state.recalls, [{ agent_id: 'agent', text: question, limit: 50 }])
  })
  await t.test('slow answer still gets a whole search', async child => {
    const f = await room(child), slow = Promise.withResolvers<void>()
    Object.assign(f.state, { answer: 'chat', unknownFact: true, recalled: found(), reply: fact, replyWait: slow.promise })
    await f.say(question)
    child.mock.timers.tick(5000)
    slow.resolve()
    await setImmediate()
    await f.drain()
    assert.deepEqual(f.played, [fact])
  })
  await t.test('general talk', async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'chat', reply: '열둘이야.' })
    await f.say('일곱 더하기 다섯은?')
    await f.drain()
    assert.deepEqual([f.played, f.state.recalls], [['열둘이야.'], []])
  })
  await t.test('search starts while the ending is still unsure', async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'chat', unknownFact: true, recalled: found(), reply: fact, ended: false })
    await f.begin(question)
    child.mock.timers.tick(300)
    await setImmediate()
    assert.deepEqual([f.state.recalls.length, f.spoken, f.played], [1, [], []])
    for (const ms of [700, 1000]) { child.mock.timers.tick(ms); await setImmediate() }
    await f.drain()
    assert.deepEqual([f.state.recalls.length, f.played], [1, [fact]])
  })
  for (const setup of [{ answer: 'recall', confidence: 0.5 }, { answer: 'chat' }]) await t.test('room state arrives during the search ' + setup.answer, async child => {
    const f = await room(child), watcher = Promise.withResolvers<void>(), searching = Promise.withResolvers<void>()
    Object.assign(f.state, setup, { active: message, unknownFact: true, recalled: found(), reply: fact, ended: false, watcherWait: watcher.promise, recallWait: searching.promise })
    await f.begin(question)
    child.mock.timers.tick(300)
    await setImmediate()
    assert.equal(f.state.recalls.length, 1)
    watcher.resolve()
    await setImmediate()
    for (const ms of [700, 1000]) { child.mock.timers.tick(ms); await setImmediate() }
    searching.resolve()
    await setImmediate()
    await f.drain()
    assert.deepEqual([f.state.recalls.length, f.played], [1, [fact]])
  })
  const looking = '아직 찾는 중이야.', unavailable = '지금은 기억을 확인할 수 없어.'
  for (const setup of [{ answer: 'recall' }, { answer: 'chat', unknownFact: true }]) {
    const wait = async (child: TestContext, recalled = found()) => {
      const f = await room(child), searching = Promise.withResolvers<void>()
      Object.assign(f.state, setup, { recalled, reply: fact, recallWait: searching.promise })
      await f.say(question)
      const step = async (ms: number) => { child.mock.timers.tick(ms); await setImmediate() }
      const recorded = () => f.db.prepare('SELECT recall_ms FROM voice_answers ORDER BY rowid').all().map(row => row.recall_ms)
      const logged = () => JSON.stringify([f.db.prepare('SELECT * FROM voice_log').all(), [...f.chat.values()]])
      return { f, step, recorded, logged, arrive: async () => { searching.resolve(); await setImmediate() } }
    }
    const late = async (child: TestContext, recalled = found()) => {
      const call = await wait(child, recalled)
      await call.step(3200)
      assert.deepEqual([call.f.played, call.f.state.recallSignals[0]?.aborted], [[looking], false])
      return call
    }
    for (const [name, recalled] of [['empty', empty], ['failed', () => new Response(null, { status: 504 })]] as const) await t.test(`${name} result arrives during the next utterance ` + setup.answer, async child => {
      const { f, step, arrive } = await late(child, recalled())
      await f.progress(2)
      const blue = '문은 파란색이야.'
      Object.assign(f.state, { answer: 'recall', reply: blue, recallWait: Promise.resolve(),
        recalled: Response.json({ source: 'memento', fragments: [{ content: blue }] }) })
      await f.begin('아니, 대문 색 기억해?')
      await step(100)
      await arrive()
      await step(1000)
      await f.drain()
      assert.deepEqual(f.played, [looking, blue])
    })
    for (const next of ['research', 'chat']) await t.test(`cancelled memory question is not retried by ${next} ` + setup.answer, async child => {
      const { f, step, arrive } = await late(child, empty())
      await f.progress(2)
      const later = next === 'research' ? '오늘 날씨를 조사해 줘.' : '대문은 무슨 색이야?'
      Object.assign(f.state, { answer: next, unknownFact: true, recallWait: Promise.resolve(), recalled: empty() })
      await f.begin(later)
      await step(100)
      await arrive()
      await step(1000)
      await f.drain()
      const expected = next === 'research' ? [question] : [question, later]
      assert.deepEqual(f.state.recalls, expected.map(text => ({ agent_id: 'agent', text, limit: 50 })))
      assert.equal(f.played.filter(text => text === '기억에서 찾지 못했어.').length, expected.length - 1)
    })
    await t.test('found in one second ' + setup.answer, async child => {
      const { f, step, arrive, recorded } = await wait(child)
      await step(1000)
      await arrive()
      await f.drain()
      await step(20_000)
      assert.deepEqual([f.played, recorded()[0]], [[fact], 1000])
    })
    for (const [name, recalled, heard] of [['found', found, fact], ['missing', empty, '기억에서 찾지 못했어.'],
      ['failed', () => new Response(null, { status: 504 }), unavailable]] as const) await t.test(`${name} in five seconds ` + setup.answer, async child => {
      const { f, step, arrive, recorded } = await late(child, recalled())
      const sounded = () => f.db.prepare('SELECT sound_ms FROM voice_answers').get()!.sound_ms
      await f.drain()
      assert.equal(sounded(), null)
      await step(1800)
      await arrive()
      await f.drain()
      assert.deepEqual([f.played, f.state.recalls.length, recorded()[0]], [[looking, heard], 1, 5000])
      assert.ok(Number(sounded()) >= 5000)
      if (name === 'found') assert.equal(f.state.asked.length, setup.answer === 'recall' ? 1 : 2)
    })
    await t.test('found while still saying so ' + setup.answer, async child => {
      const { f, arrive } = await late(child)
      await f.progress(2)
      await arrive()
      assert.deepEqual(f.played, [looking])
      await f.drain()
      assert.deepEqual(f.played, [looking, fact])
    })
    await t.test('nothing within the request limit ' + setup.answer, async child => {
      const { f, step, recorded } = await late(child)
      await f.drain()
      await step(6799)
      assert.deepEqual(f.played, [looking])
      await step(1)
      await f.drain()
      await step(20_000)
      assert.deepEqual([f.played, f.state.recalls.length, recorded()[0]], [[looking, unavailable], 1, 10_000])
    })
    for (const heard of [true, false]) await t.test(`new speech ${heard ? 'after' : 'while'} saying so ` + setup.answer, async child => {
      const { f, step, arrive, logged } = await late(child)
      if (heard) await f.drain()
      await step(1800)
      Object.assign(f.state, { recallWait: Promise.resolve(), recalled: found(), answer: 'recall', reply: '문은 파란색이야.' })
      await f.say('아니, 대문 색 기억해?', owner, true)
      await arrive()
      await f.drain()
      await step(20_000)
      assert.deepEqual([f.played, f.state.recallSignals[0]?.aborted], [[looking, '문은 파란색이야.'], true])
      assert.ok(!logged().includes(fact))
    })
    await t.test('stopped by voice ' + setup.answer, async child => {
      const { f, step, arrive, logged } = await late(child)
      await f.drain()
      f.state.answer = 'stop_speaking'
      await f.say('이제 그만 말해')
      await arrive()
      await step(20_000)
      assert.deepEqual([f.played, logged().includes(fact)], [[looking], false])
    })
    await t.test('hung up ' + setup.answer, async child => {
      const { f, step, arrive, logged, recorded } = await late(child)
      await f.drain()
      await step(1800)
      await f.leave()
      const before = logged()
      await arrive()
      await step(20_000)
      assert.deepEqual([f.played, f.posts, logged(), recorded()[0]], [[looking], [], before, null])
    })
  }
  await t.test('speech during the search', async child => {
    const f = await room(child), searching = Promise.withResolvers<void>()
    Object.assign(f.state, { answer: 'chat', unknownFact: true, recalled: found(), reply: fact, recallWait: searching.promise })
    await f.say(question)
    assert.equal(f.state.recalls.length, 1)
    Object.assign(f.state, { unknownFact: false, reply: '그래, 산책 얘기하자.' })
    await f.say('아니야, 산책 얘기하자.')
    searching.resolve()
    await setImmediate()
    await f.drain()
    assert.deepEqual(f.played, ['그래, 산책 얘기하자.'])
  })
})

test('voice_asking_what_an_agent_or_project_is_doing_reads_the_server_without_handing_over_or_asking_back', async t => {
  const agent = '오비서는 지금 무슨 일 하고 있어?', busy = { turns: { helper: 'turn_active' } }
  const projects = [{ id: 'moon', name: '달빛 도서관', private: false }, { id: 'secret', name: '그늘 창고', private: true }]
  const items = [{ title: '#4321 대출 화면 정리 src/app/main.ts', stage: 'build', status: 'running' }, { title: '끝난 일', stage: 'done', status: 'done' }]
  const unsure = { answer: 'research', confidence: 0.4, probabilities: { research: 0.4, status: 0.3, agent_status: 0.2 } }
  for (const [name, setup, words, heard] of [
    ['busy', { answer: 'agent_status', ...busy }, agent, '오비서는 지금 일하는 중이야.'],
    ['unsure choice', { answer: 'agent_status', confidence: 0.4, ...busy }, agent, '오비서는 지금 일하는 중이야.'],
    ['taken for room status', { answer: 'status', ...busy }, agent, '오비서는 지금 일하는 중이야.'],
    ['split choice', { ...unsure, ...busy }, agent, '오비서는 지금 일하는 중이야.'],
    ['split choice after calling the name', { ...unsure, ...busy }, '오비서야, 지금 무슨 일 하고 있어?', '오비서는 지금 일하는 중이야.'],
    ['idle', { answer: 'agent_status', turns: { helper: 'idle' } }, agent, '오비서는 지금 하는 일이 없어.'],
    ['unreadable', { answer: 'agent_status' }, agent, '지금은 확인할 수 없어.'],
    ['project', { answer: 'agent_status', projects, items }, '달빛 도서관 프로젝트 지금 어디까지 됐어?', '달빛 도서관에서 대출 화면 정리, 지금 구현 단계야.'],
    ['project taken for room status', { answer: 'status', projects, items }, '달빛 도서관은 어떻게 돼 가?', '달빛 도서관에서 대출 화면 정리, 지금 구현 단계야.'],
    ['project waiting for a decision without stage names', { answer: 'agent_status', projects, boardDown: true, items: [{ ...items[0], title: '대출 화면 정리', status: 'needs_decision' }, { ...items[0], title: '책장 점검' }] },
      '달빛 도서관 프로젝트 지금 어디까지 됐어?', '달빛 도서관에서 대출 화면 정리는 결정을 기다리고 있어. 책장 점검, 지금 진행 중이야.'],
    ['private project', { answer: 'agent_status', projects, items }, '그늘 창고 프로젝트 지금 뭐 하고 있어?', '지금은 확인할 수 없어.'],
  ] as const) await t.test(name, async child => {
    const f = await room(child)
    Object.assign(f.state, setup, { reply: '무엇을 할까?' })
    await f.say(words)
    await f.drain()
    assert.deepEqual([f.played, f.state.handoffs, f.state.approvals], [[heard], [], 0])
    assert.ok(!f.state.looked.some(path => path.includes('secret')))
  })
  await t.test('work handed over in this call', async child => {
    const f = await room(child)
    await f.nameFirst('오비서한테 회의록 찾아달라고 해 줘', '회의록 검색')
    f.settle(f.state.handoffs[0])
    await f.poll()
    f.state.looked.length = 0
    for (const answer of ['agent_status', 'status']) {
      f.state.answer = answer
      await f.say(agent)
      await f.drain()
      assert.equal(f.played.at(-1), '오비서가 회의록을 아직 찾아보는 중이야.')
    }
    assert.deepEqual([f.state.handoffs.length, f.state.looked], [1, []])
  })
})

test('voice_project_status_survives_a_misheard_name_and_an_agent_name_in_front', async t => {
  const moon = { id: 'moon', name: '달빛 도서관', private: false }, move = { id: 'move', name: '서고지기 이사 준비', private: false }
  const items = [{ title: '대출 화면 정리', stage: 'build', status: 'running' }], idle = { archive: 'idle' }
  const sun = { ...moon, id: 'sun', name: '잘빛 도서관' }, unclear = '탈빛 도서관 지금 어디까지 됐어?', which = '달빛 도서관, 잘빛 도서관 중 어느 프로젝트야?'
  const told = (name: string) => `${name}에서 대출 화면 정리, 지금 구현 단계야.`, missing = '어느 프로젝트인지 찾지 못했어.', unknown = '지금은 확인할 수 없어.'
  for (const [name, projects, words, heard] of [
    ['another vowel', [moon], '달빛 도소관 프로젝트 지금 어디까지 됐어?', told(moon.name)],
    ['another first consonant', [moon], '지금 탈빛 도서관은 어디까지 됐어?', told(moon.name)],
    ['missing last consonant with other spacing', [moon], '달비 도 서관에서 뭐 하고 있어?', told(moon.name)],
    ['another letter', [{ ...moon, name: 'Moon Shelf' }], 'moon shalf 지금 어디까지 됐어?', told('Moon Shelf')],
    ['two sounds away', [moon], '탈빛 도소관 지금 어디까지 됐어?', unknown],
    ['another number', [{ ...moon, name: '달빛 도서관 1' }], '달빛 도서관 2 지금 어디까지 됐어?', unknown],
    ['misheard private project', [{ ...moon, id: 'secret', private: true }], '달빛 도소관 지금 어디까지 됐어?', unknown],
    ['two similar projects', [moon, sun], unclear, which],
    ['three similar projects', [moon, sun, { ...moon, id: 'star', name: '발빛 도서관' }], unclear, '달빛 도서관, 잘빛 도서관 말고도 비슷한 프로젝트가 있어. 어느 프로젝트야?'],
    ['short name one sound away', [{ ...moon, name: '달빛' }], '달빗 지금 어디까지 됐어?', unknown],
    ['short name', [{ ...moon, name: '달빛' }], '달빛 지금 어디까지 됐어?', told('달빛')],
    ['similar private project', [moon, { ...moon, id: 'secret', name: '잘빛 도서관', private: true }], '탈빛 도서관 지금 어디까지 됐어?', missing],
    ['exact name beside a similar one', [{ ...moon, id: 'sun', name: '잘빛 도서관' }, moon], '달빛 도서관 지금 어디까지 됐어?', told(moon.name)],
    ['longer misheard name beside a short one', [{ ...moon, id: 'sun', name: '달빛' }, moon], '달빛 도소관 지금 어디까지 됐어?', told(moon.name)],
    ['agent name in front', [move], '서고지기 이사 준비 지금 어디까지 됐어?', told(move.name)],
    ['agent name in front of a misheard name', [move], '서고지기 이사 춘비는 어디까지 됐어?', told(move.name)],
    ['own name in front', [{ ...move, name: '비서방 이사 준비' }], '비서방 이사 준비 지금 어디까지 됐어?', told('비서방 이사 준비')],
    ['only the agent name', [move], '서고지기 지금 뭐 하고 있어?', '서고지기는 지금 하는 일이 없어.'],
    ['project named like the agent', [{ ...move, name: '서고지기' }], '서고지기 지금 뭐 하고 있어?', '서고지기는 지금 하는 일이 없어.'],
  ] as const) await t.test(name, async child => {
    const f = await room(child, undefined, [...projects])
    Object.assign(f.state, { answer: 'agent_status', items, turns: idle })
    await f.say(words)
    await f.drain()
    assert.deepEqual([f.played, f.state.handoffs, f.state.looked.filter(path => path.includes('secret'))], [[heard], [], []])
  })
  for (const [answer, project, heard] of [
    ['agent_status', move, told(move.name)], ['status', move, told(move.name)],
    ['status', { ...move, name: '서고지기' }, '서고지기가 회의록을 아직 찾아보는 중이야.'],
  ] as const) await t.test(`agent already working for this call ${answer} ${project.name}`, async child => {
    const f = await room(child, undefined, [project])
    Object.assign(f.state, { items, turns: idle })
    await f.nameFirst('서고지기한테 회의록 찾아달라고 해 줘', '회의록 검색')
    f.settle(f.state.handoffs[0])
    await f.poll()
    f.state.answer = answer
    await f.say(project.name + ' 지금 어디까지 됐어?')
    await f.drain()
    assert.equal(f.played.at(-1), heard)
  })
  const ask = async (child: TestContext, projects: Listed[] = [moon, sun]) => {
    const f = await room(child, undefined, projects)
    Object.assign(f.state, { answer: 'agent_status', items, turns: idle })
    await f.say(unclear)
    await f.drain()
    assert.deepEqual(f.played, [which])
    Object.assign(f.state, { answer: 'chat', reply: '그래.' })
    return f
  }
  for (const words of ['잘빛 도서관', '잘빛 도서관이야', '잘빛 도서관 말한 거야.', '잘빛 도소관']) await t.test('answered with ' + words, async child => {
    const f = await ask(child)
    f.state.looked.length = 0
    await f.say(words)
    await f.drain()
    assert.deepEqual([f.played, f.state.handoffs], [[which, told(sun.name)], []])
    assert.ok(f.state.looked.includes('/api/projects/sun/status') && !f.state.looked.some(path => path.includes('moon')))
  })
  await t.test('answered after the project became private', async child => {
    const f = await ask(child)
    f.state.projects = [moon, { ...sun, private: true }]
    await f.say(sun.name)
    await f.drain()
    assert.deepEqual([f.played, f.state.looked.filter(path => path.includes('sun'))], [[which, unknown], []])
  })
  for (const [words, setup, heard] of [
    ['아니, 됐어', {}, '그래.'], ['잘빛 도서관 말고', {}, '그래.'], ['탈빛 도서관', {}, '그래.'],
    ['잘빛 도서관 이름 누가 지었지?', { answer: 'recall' }, '기억에서 찾지 못했어.'],
    [unclear, { answer: 'agent_status' }, missing],
  ] as const) await t.test('asked once and then heard ' + words, async child => {
    const f = await ask(child)
    Object.assign(f.state, setup)
    await f.say(words)
    await f.drain()
    f.state.answer = 'chat'
    await f.say(sun.name)
    await f.drain()
    assert.deepEqual([f.played, f.state.looked.filter(path => path.includes('sun'))], [[which, heard, '그래.'], []])
  })
  await t.test('work for the project is handed over', async child => {
    const f = await ask(child)
    f.state.answer = 'research'
    await f.say('잘빛 도서관 자료 찾아 줘')
    await f.drain()
    assert.deepEqual([f.state.handoffs.length, f.state.looked.filter(path => path.includes('sun'))], [1, []])
  })
  await t.test('the next call does not remember the question', async child => {
    const f = await ask(child)
    await f.leave()
    await f.restart()
    await f.say(sun.name)
    await f.drain()
    assert.deepEqual(f.played, [which, '그래.'])
  })
  await t.test('agent called apart from the project name', async child => {
    const f = await room(child, undefined, [moon])
    f.state.agents = [{ id: 'archive', name: '서고지기', peer_keywords: ['호칭:달빛'] }]
    await f.leave()
    await f.restart()
    Object.assign(f.state, { answer: 'agent_status', items, turns: idle })
    await f.say('달빛 도서관 말고 달빛은 지금 뭐 하고 있어?')
    await f.drain()
    assert.deepEqual(f.played, ['서고지기는 지금 하는 일이 없어.'])
  })
  await t.test('first question right after joining', async child => {
    const f = await room(child, undefined, [moon])
    Object.assign(f.state, { answer: 'research', confidence: 0.4, probabilities: { research: 0.4, status: 0.3, agent_status: 0.2 }, items })
    await f.say('달빛 도서관 지금 어디까지 됐어?')
    await f.drain()
    assert.deepEqual([f.played, f.state.handoffs], [[told(moon.name)], []])
  })
  await t.test('the list read at joining ends after a newer one', async child => {
    const f = await room(child), late = Promise.withResolvers<void>()
    await f.leave()
    f.state.listWait = late.promise
    await f.restart()
    Object.assign(f.state, { listWait: Promise.resolve(), projects: [moon], answer: 'agent_status', items })
    await f.say('달빛 도서관 지금 어디까지 됐어?')
    await f.drain()
    late.resolve()
    await setImmediate()
    Object.assign(f.state, { answer: 'research', confidence: 0.4, probabilities: { research: 0.4, status: 0.3, agent_status: 0.2 } })
    await f.say('달빛 도서관 지금 어디까지 됐어?')
    await f.drain()
    assert.deepEqual(f.played, [told(moon.name), told(moon.name)])
  })
  await t.test('project list is down', async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'agent_status', turns: idle, listDown: true })
    await f.say('서고지기 지금 뭐 하고 있어?')
    await f.drain()
    assert.deepEqual(f.played, ['서고지기는 지금 하는 일이 없어.'])
  })
})

test('voice_long_work_is_mentioned_once_after_ten_seconds', async t => {
  const f = await room(t), still = '아직 보고 있어.'
  await f.say('오비서한테 회의록 찾아달라고 해 줘')
  await f.drain()
  f.settle(f.state.handoffs[0])
  await f.poll()
  assert.ok(!f.played.includes(still))
  for (let i = 0; i < 5; i++) { t.mock.timers.tick(10_000); await f.poll(); await f.drain() }
  assert.equal(f.played.filter(text => text === still).length, 1)
  const before = f.played.length
  await f.say('응.')
  await f.drain()
  assert.equal(f.played.length, before)
  f.state.answer = 'status'
  await f.say('어떻게 돼 가?')
  await f.drain()
  assert.deepEqual(f.played.slice(before), ['오비서가 회의록을 아직 찾아보는 중이야.'])
})

test('voice_interrupted_result_continues_once_after_the_answer_unless_told_to_stop', async t => {
  const first = '내가 그 일을 찾아봤어. 창고는 북쪽이야.', rest = '열쇠는 둘째 서랍에 있어.'
  for (const [name, answer, words, expected] of [['talk', 'chat', '아, 그렇구나 고마워 비서야', ['반가워.', rest]],
    ['asked to repeat', 'repeat', '뭐라고?', ['반가워.']],
    ['stop speaking', 'stop_speaking', '그만 말해', []], ['stop', 'stop', '멈춰', [absent]]] as const) await t.test(name, async child => {
    const f = await room(child)
    await f.say('자료 찾아 줘')
    await f.drain()
    f.settle(f.commands()[0], '창고는 북쪽이야. ' + rest)
    await f.poll()
    await f.progress(Buffer.byteLength(first + ' 열쇠', 'utf16le'))
    Object.assign(f.state, { answer, reply: '반가워.' })
    f.played.length = 0
    const asked = Date.now()
    await f.say(words, owner, true)
    await f.drain()
    assert.deepEqual([f.played, Date.now() - asked], [expected, 1000])
    await f.poll()
    await f.drain()
    assert.deepEqual(f.played, expected)
  })
  await t.test('cannot be read aloud', async child => {
    const f = await room(child)
    await f.say('자료 찾아 줘')
    await f.drain()
    f.settle(f.commands()[0], '창고는 북쪽이야. ' + rest)
    await f.poll()
    await f.progress(Buffer.byteLength(first + ' 열쇠', 'utf16le'))
    Object.assign(f.state, { answer: 'chat', reply: '반가워.', rejectTtsFor: rest })
    await f.say('고마워 비서야', owner, true)
    await f.progress(2)
    await f.say('오늘 날씨는 좋지?', owner, true)
    await f.drain()
    assert.equal(f.spoken.filter(text => text === rest).length, 1)
    assert.equal(f.played.filter(text => text === written).length, 1)
  })
  await t.test('interrupted again before it continues', async child => {
    const f = await room(child)
    await f.say('자료 찾아 줘')
    await f.drain()
    f.settle(f.commands()[0], '창고는 북쪽이야. ' + rest)
    await f.poll()
    await f.progress(Buffer.byteLength(first + ' 열쇠', 'utf16le'))
    Object.assign(f.state, { answer: 'chat', reply: '반가워.' })
    f.played.length = 0
    await f.say('고마워 비서야', owner, true)
    await f.progress(2)
    f.state.reply = '맑아.'
    await f.say('오늘 날씨는 좋지?', owner, true)
    await f.drain()
    assert.deepEqual(f.played, ['반가워.', '맑아.', rest])
  })
})
