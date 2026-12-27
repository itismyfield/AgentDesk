import { test, type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempDisposableSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setImmediate } from 'node:timers/promises'
import { randomUUID } from 'node:crypto'
import { openVoiceDb, prune, VoiceBudget } from '../src/budget.ts'
import { connectVoice } from '../src/connect.ts'
import { modelConfig, ttsFrameBytes } from '../src/model_config.ts'
import { voiceTransport } from '../src/transport.ts'

const snow = (n: number) => String((BigInt(Date.now() - 1420070400000 + 1000) << 22n) + BigInt(n))
const owner = snow(1), channel = snow(2), parent = snow(3), message = snow(4)
const turn = (id: string) => `discord:${channel}:${id}`
const origin = (id: string) => `dlg:${turn(id)}#delivered`

async function room(t: TestContext) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  const dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  t.after(() => dir.remove())
  const posts: { bot: string; content: string; channel_id: string }[] = [], spoken: string[] = []
  const cancels: unknown[] = [], closed: string[] = [], classified: string[] = [], played: string[] = [], ttsCalls: string[][] = []
  const state = {
    allowed: true, answer: 'research', confidence: 1, text: '', asr: 1 as number | null, ended: true, active: '', background: false,
    decision: {} as Record<string, unknown>, failedSend: '', pending: false, approvals: 0,
    dailyLimited: [] as string[], voice: 'Kore', chatTtsFailure: false, answerStatus: 0, ttsStatus: 0, rejectTtsFor: '', rejectTtsCount: 0, decisionFailure: false, changeDuringClassification: '', results: new Map<string, object>(), transcripts: [] as object[], failures: 0,
  }
  let key = ''
  async function api(path: string, init: RequestInit) {
    const body = init.body && JSON.parse(String(init.body))
    const url = new URL(path, 'http://localhost')
    if (url.pathname === '/api/decision') {
      classified.push(body.state)
      if (state.decisionFailure) throw new Error()
      if (state.changeDuringClassification) state.active = state.changeDuringClassification
      return Response.json({ answer: state.answer, confidence: state.confidence })
    }
    if (path === '/api/discord/send') {
      posts.push(body)
      if (state.failedSend === body.bot) throw new Error()
      return Response.json({ ok: true, ...body, message_id: message })
    }
    if (path.startsWith('/api/decisions')) {
      const header = new Headers(init.headers).get('x-agentdesk-decision-owner')
      if (path === '/api/decisions') {
        assert.match(header!, /^[a-f0-9]{64}$/)
        key = header!
        state.approvals++
        state.decision = { ...body, multiple: false, ok: true, created: true, request_id: randomUUID(), target_channel_id: body.target.channel_id,
          logical_channel_id: parent, publication: state.pending ? 'posting' : 'disabled', lifecycle: 'open',
          forum_thread_id: snow(5), selected_option: null, closed_at: null }
      } else {
        assert.equal(header, key)
        if (path.endsWith('/close')) closed.push(path)
      }
      return Response.json(state.decision)
    }
    if (path === `/api/channels/${channel}/watcher-state`) {
      if (!state.active) return new Response(null, { status: 404 })
      return new Response(`{"mailbox_active_user_msg_id":${state.active},"relay_health":{"channel_id":${channel},"active_turn":"${state.background ? 'explicit_background' : 'foreground'}"}}`)
    }
    if (path === `/api/turns/${channel}/cancel`) {
      cancels.push(body)
      return new Response(null, { status: 409 })
    }
    if (url.pathname === '/api/agents/agent/transcripts' && url.searchParams.get('channel_id') === channel)
      return Response.json({ agent_id: 'agent', transcripts: state.transcripts })
    if (url.pathname === '/api/agents/agent/input-result') {
      const result = state.results.get(url.searchParams.get('origin_id')!)
      return result ? Response.json(result) : new Response(null, { status: 404 })
    }
    throw new Error('unexpected path')
  }
  const db = openVoiceDb(dir.path)
  t.after(() => db.close())
  async function start() {
    const session = connectVoice({ callId: randomUUID(), ownerId: owner, generation: 1, channelId: channel,
      parentId: parent, guildId: snow(6), agentId: 'agent', ownerVerified: true, externalConsent: true }, {
      api, config: modelConfig({ voice: state.voice }), budget: new VoiceBudget(db), authorized: () => state.allowed,
      failed() { state.failures++ },
      call: { leave() {}, stopPlayback() {}, play(frame) { played.push(frame.pcm16.toString('utf16le')); return true } },
      async *interaction(path, body, signal) {
        const failure = body.response_format.type === 'text' ? state.answerStatus : state.ttsStatus
        if (failure) return yield* voiceTransport(async () => new Response(null, { status: failure })).interaction(path, body, signal)
        if (body.response_format.type === 'text') yield { type: 'text', text: '테스트 대답.' }
        else {
          spoken.push(body.input)
          ttsCalls.push([body.input, body.model])
          if (state.dailyLimited.includes(body.model)) return yield* voiceTransport(async () => new Response(
            JSON.stringify({ error: { message: `Rate limit exceeded for model ${body.model} (limit: 100 requests per day on Tier 1).`, code: 'too_many_requests' } }),
            { status: 429, headers: { 'retry-after': '600' } })).interaction(path, body, signal)
          if (body.input === state.rejectTtsFor && state.rejectTtsCount > 0) {
            state.rejectTtsCount--
            yield { type: 'error', status: 429, rejected: true }
            return
          }
          if (state.chatTtsFailure) {
            yield { type: 'audio', pcm16: Buffer.alloc(ttsFrameBytes, 3) }
            yield { type: 'error', status: 429 }
            return
          }
          yield { type: 'audio', pcm16: Buffer.from(body.input, 'utf16le') }
        }
        yield { type: 'complete', usage: { total_input_tokens: 1, total_output_tokens: 1, total_tokens: 2 } }
      },
      models: () => ({
        async detect(pcm: Buffer): Promise<[number, Buffer][]> { return [[1, pcm]] },
        async end() { return state.ended },
        async transcribe() { return { text: state.text, confidence: state.asr } },
        close() {},
      }),
    })
    await session.receive({ type: 'joined', generation: 1 })
    await setImmediate()
    return session
  }
  let session = await start()
  return {
    db, state, posts, cancels, closed, classified, spoken, played, ttsCalls, commands: () => posts.filter(x => x.bot === 'command'),
    async say(text: string, userId = owner) {
      state.text = text
      await session.receive({ type: 'frame', userId, generation: 1, pcm16: Buffer.alloc(640, 12) })
      t.mock.timers.tick(1000)
      await setImmediate()
    },
    async poll() { await session.poll(); await setImmediate() },
    async arrival() {
      await session.receive({ type: 'participant', generation: 1, userId: snow(10), present: true })
    },
    async progress(bytes: number) {
      await session.receive({ type: 'playbackProgress', generation: 1, userId: owner, acceptedBytes: bytes })
    },
    async finishClip() {
      await session.receive({ type: 'playbackStopped', generation: 1, userId: owner, reason: 'finished' })
    },
    async leave() { await session.receive({ type: 'left', generation: 1 }); await setImmediate() },
    async restart() { session = await start() },
    result(id: string, text: string, outcome = 'completed', target = parent) {
      state.results.set(origin(id), { ok: true, contract: 'input-result-v1', origin_id: origin(id), agent_id: 'agent',
        channel_id: target, turn_id: turn(id), consumption: 'consumed', terminal: { outcome, status: 'success',
          final_answer_boundary: { turn_id: turn(id) }, final_answer_text: text, summary: text } })
    },
  }
}

test('voice_missing_asr_confidence_allows_owner_request', async t => {
  const f = await room(t)
  f.state.asr = null
  await f.say('보고서 찾아줘')
  assert.deepEqual(f.classified, ['보고서 찾아줘'])
  assert.equal(f.commands().length, 1)
})

test('voice_request_authority', async t => {
  const f = await room(t)
  const before = f.spoken.length
  await f.arrival()
  await f.finishClip()
  assert.match(f.played[1], /글로 기록/)
  await f.say(f.played[1])
  await f.say('외부로 보내지 마', snow(8))
  assert.equal(f.spoken.length, before)
  f.state.asr = 0.5
  await f.say('반복')
  await f.say('반복')
  assert.equal(f.spoken.length, before + 2)
  assert.match(f.spoken.at(-1)!, /하지 않았/)
  assert.deepEqual(f.classified, [])
  f.state.asr = 1
  f.state.confidence = 0.6
  await f.say('이거 조사해 줘')
  assert.equal(f.state.approvals, 0)
  f.state.confidence = 1
  f.state.answer = 'work'
  await f.say('합쳐 줘')
  assert.equal(f.state.approvals, 1)
  f.state.allowed = false
  await f.say('조사')
  assert.equal(f.commands().length, 0)
  assert.equal(f.closed.length, 1)
})

test('voice_approval_once', async t => {
  const f = await room(t)
  f.state.answer = 'work'
  await f.say('브랜치를 강제로 삭제해')
  const d = f.state.decision
  assert.equal(d.record_only, true)
  assert.equal(d.recipient, undefined)
  await f.say('응, 해')
  assert.equal(f.state.approvals, 1)
  const approved = { ...d, lifecycle: 'closed', selected_option: 1, selected_options: [1] }
  for (const change of [{ request_id: randomUUID() }, { context: '변조' }, { target_channel_id: parent }, { recipient: snow(7) }]) {
    f.state.decision = { ...approved, ...change }
    await f.poll()
  }
  assert.deepEqual(f.commands(), [])
  f.state.decision = approved
  await Promise.all([f.poll(), f.poll()])
  await f.poll()
  assert.deepEqual(f.commands().map(x => x.content), [d.context])
  await f.say('결제해')
  Object.assign(f.state.decision, { lifecycle: 'closed', selected_option: 2, selected_options: [2] })
  await f.poll()
  await f.say('배포해')
  assert.equal(f.state.approvals, 3)
  await f.leave()
  f.state.decision.lifecycle = 'closed'
  f.state.decision.selected_option = 1
  f.state.decision.selected_options = [1]
  await f.poll()
  assert.equal(f.commands().length, 1)
  assert.ok(f.closed.includes(`/api/decisions/${f.state.decision.request_id}/close`))
})

test('voice_decision_visibility and voice_confirmation_is_not_turn', async t => {
  const f = await room(t)
  f.state.pending = true
  f.state.answer = 'work'
  await f.say('바꿔줘')
  const d = f.state.decision, before = f.spoken.length
  await f.poll()
  assert.equal(f.spoken.length, before)
  d.publication = 'disabled'
  await f.poll()
  await f.poll()
  assert.equal(f.spoken.length, before + 1)
  assert.equal(f.posts.filter(x => x.bot === 'notify' && x.channel_id === channel && x.content.includes(String(d.forum_thread_id))).length, 1)
  await f.leave()
  await f.restart()
  await f.poll()
  assert.deepEqual(f.commands(), [])
})

test('voice_request_delivery and voice_departure_keeps_text', async t => {
  const f = await room(t)
  await f.say('보고서 찾아줘')
  assert.equal(f.commands().length, 1)
  assert.equal(f.commands()[0].channel_id, channel)
  assert.match(f.commands()[0].content, /읽기·조사만 한다.*글로 묻는다.*보고서 찾아줘/s)
  assert.equal(f.spoken.filter(x => x === '찾아볼게요.').length, 1)
  await f.progress(Buffer.byteLength('찾아볼게요.', 'utf16le'))
  await f.finishClip()
  f.result(message, '조회 완료.')
  await f.poll()
  await f.poll()
  assert.equal(f.spoken.filter(x => x === '조회 완료.').length, 1)
  assert.equal(f.played.filter(x => x === '조회 완료.').length, 1)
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
  f.state.transcripts = [...providers, 'failed', 'foreign', 'running', 'child'].map((provider, n) => {
    const id = snow(20 + n)
    f.result(id, provider + ' 끝.', n === 3 ? 'failed' : 'completed', n === 4 ? snow(9) : parent)
    if (n === 5) f.state.results.set(origin(id), { terminal: null })
    return { turn_id: turn(id), channel_id: channel, provider, assistant_message: '중간', events: ['도구'], dispatch_id: n === 6 ? 'task' : null }
  })
  await f.poll()
  await f.poll()
  assert.deepEqual(f.spoken.filter(x => x.endsWith('끝.')).sort(), providers.map(p => p + ' 끝.').sort())
  assert.ok(!f.spoken.some(x => /중간|도구/.test(x)))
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
  assert.equal(f.played.at(-1), '현재 작업이 실행 중이에요.')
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
  f.state.results.set(origin(id), { ...done, terminal: { outcome: 'completed', status: 'partial', summary: null,
    confirmed_at: new Date().toISOString(), final_answer_text: null, final_answer_boundary: null,
    answer_absence_reason: 'record_missing' } })
  await f.poll()
  f.state.results.set(origin(id), done)
  await f.poll()
  await f.poll()
  assert.equal(f.spoken.filter(x => x === '늦은 답.').length, 1)
})

test('voice_uncertain_send_never_replays', async t => {
  const f = await room(t)
  f.state.failedSend = 'command'
  await f.say('자료 찾아줘')
  await f.restart()
  await f.poll()
  assert.equal(f.commands().length, 1)
  assert.ok(f.posts.some(p => p.bot === 'notify' && p.content.includes('보냈는지')))
  assert.ok(!f.spoken.includes('찾아볼게요.'))
})

test('voice_transcript_expires', async t => {
  const f = await room(t)
  await f.say('보고서 확인해 줘')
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

test('voice_interrupted_reply_is_not_heard', async t => {
  const f = await room(t)
  f.state.answer = 'status'
  f.state.active = message
  await f.say('상태 알려줘')
  const complete = f.played.at(-1)!
  await f.progress(Buffer.byteLength(complete, 'utf16le'))
  await f.finishClip()
  f.state.active = ''
  await f.say('다시 알려줘')
  assert.equal(f.played.at(-1), '확인된 전경 작업이 없어요.')
  await f.progress(2)
  await f.leave()
  const log = f.db.prepare("SELECT transcript FROM recent_voice_log WHERE speaker='assistant'")
  assert.deepEqual(log.all().map(r => r.transcript), ['현재 작업이 실행 중이에요.'])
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
})

test('voice_uncertain_intent_is_always_answered_aloud_and_never_posted', async t => {
  const f = await room(t)
  const asked = /다시 말씀/, declined = /하지 않았/
  const hear = async (text: string, reply: RegExp) => {
    const before = f.played.length
    await f.say(text)
    assert.equal(f.played.length, before + 1)
    assert.match(f.played.at(-1)!, reply)
  }
  f.state.active = message
  f.state.answer = 'work'
  f.state.confidence = 0.6
  await hear('그거 합쳐 줘', asked)
  for (const text of ['그거 말이야', '이건 뭐야', '잘 모르겠어']) await hear(text, declined)
  f.state.answer = 'status'
  await hear('배포 상태 알려줘', /실행 중/)
  f.state.answer = 'work'
  await hear('그거 합쳐 줘', asked)
  await hear('그거 합쳐 달라고', declined)
  for (const answer of ['work', 'research', 'stop']) {
    f.state.answer = answer
    await hear('그거 합쳐 줘', declined)
  }
  f.state.confidence = 1
  f.state.decisionFailure = true
  await hear('보고서 찾아줘', declined)
  assert.equal(f.state.approvals, 0)
  assert.deepEqual(f.posts, [])
  assert.deepEqual(f.cancels, [])
  f.state.decisionFailure = false
  f.state.answer = 'work'
  f.state.confidence = 0.95
  await f.say('합쳐 줘')
  assert.equal(f.state.approvals, 1)
  assert.deepEqual(f.commands(), [])
})

test('voice_uncertain_stop_still_silences_the_reply', async t => {
  const f = await room(t)
  f.state.answer = 'chat'
  await f.say('이야기해 줘')
  assert.equal(f.played.at(-1), '테스트 대답.')
  f.state.answer = 'stop'
  f.state.confidence = 0.7
  await f.say('멈춰')
  assert.match(f.played.at(-1)!, /다시 말씀/)
  await f.finishClip()
  assert.equal(f.db.prepare("SELECT count(*) AS count FROM voice_log WHERE speaker='assistant' AND transcript='테스트 대답.'").get()!.count, 0)
})

test('voice confirms two rejected synthesis attempts and notifies only the active room', async t => {
  for (const intent of ['status', 'chat']) {
    await t.test(intent, async child => {
      const f = await room(child)
      f.state.answer = intent
      f.state.active = message
      const text = intent === 'status' ? '현재 작업이 실행 중이에요.' : '테스트 대답.'
      f.state.rejectTtsFor = text
      f.state.rejectTtsCount = 2
      await f.say('새 질문')
      assert.equal(f.spoken.filter(x => x === text).length, 1)
      assert.deepEqual(f.posts, [])
      child.mock.timers.tick(1000)
      await setImmediate()
      assert.equal(f.spoken.filter(x => x === text).length, 2)
      assert.deepEqual(f.posts, [{ bot: 'notify', channel_id: channel, content: text }])
      assert.equal(f.commands().length, 0)
      assert.equal(f.db.prepare('SELECT sum(micros) AS cost FROM voice_usage WHERE limited=1').get()!.cost, 0)
    })
  }
})

test('voice_daily_limit_switches_model_until_reset_and_never_ends_silent', async t => {
  const f = await room(t), lite = 'gemini-3.8-flash-lite-tts', flash = 'gemini-3.8-flash-tts', reply = '테스트 대답.'
  f.state.answer = 'chat'
  async function models(text: string) {
    f.ttsCalls.length = f.played.length = 0
    await f.say(text)
    return f.ttsCalls.filter(([input]) => input === reply).map(([, model]) => model)
  }
  f.state.dailyLimited = [lite]
  for (const expected of [[lite, flash], [flash]]) {
    assert.deepEqual(await models('안녕'), expected)
    assert.deepEqual(f.played, [reply])
  }
  t.mock.timers.tick(600_000)
  assert.deepEqual(await models('안녕'), [lite, flash])
  assert.deepEqual(f.posts, [])
  f.state.dailyLimited = [lite, flash]
  await models('안녕')
  assert.deepEqual(f.played, ['지금은 소리로 읽을 수 없어서 글로 남겼어요.'])
  assert.deepEqual(f.posts, [{ bot: 'notify', channel_id: channel, content: reply }])
})

test('voice_failed_turn_is_told_aloud_and_claims_a_note_only_after_it_is_sent', async t => {
  const reply = '테스트 대답.', noted = '지금은 소리로 읽을 수 없어서 글로 남겼어요.', unanswered = '지금은 답을 드리지 못했어요.'
  for (const [name, broken, heard, posted] of [
    ['answer model fails', { answerStatus: 503 }, unanswered, unanswered],
    ['synthesis is rejected twice', { ttsStatus: 429 }, noted, reply],
    ['synthesis server fails', { ttsStatus: 502 }, noted, reply],
    ['the note is not sent either', { ttsStatus: 502, failedSend: 'notify' }, unanswered, reply],
  ] as const) await t.test(name, async child => {
    const f = await room(child)
    Object.assign(f.state, { answer: 'chat' }, broken)
    f.played.length = 0
    await f.say('안녕')
    child.mock.timers.tick(1000)
    await setImmediate()
    assert.deepEqual(f.played, [heard])
    assert.deepEqual(f.posts.map(x => x.content), [posted])
  })
})

test('voice_fixed_phrases_are_synthesized_once_per_voice', async t => {
  const f = await room(t), phrase = '찾아볼게요.'
  const count = (list: string[]) => list.filter(x => x === phrase).length
  await f.say('보고서 찾아줘')
  await f.restart()
  await f.say('다른 보고서 찾아줘')
  assert.deepEqual([count(f.spoken), count(f.played)], [1, 2])
  f.state.voice = 'Puck'
  await f.restart()
  await f.say('또 다른 보고서 찾아줘')
  assert.deepEqual([count(f.spoken), count(f.played)], [2, 3])
})

test('voice rejected synthesis cannot retry or notify after departure', async t => {
  const f = await room(t)
  f.state.answer = 'chat'
  f.state.rejectTtsFor = '테스트 대답.'
  f.state.rejectTtsCount = 2
  await f.say('새 질문')
  await f.leave()
  t.mock.timers.tick(1000)
  await setImmediate()
  assert.equal(f.spoken.filter(x => x === '테스트 대답.').length, 1)
  assert.deepEqual(f.posts, [])
})

test('voice unfinished silence does not authorize ambiguous or consequential requests', async t => {
  const f = await room(t)
  f.state.ended = false
  f.state.answer = 'work'
  f.state.confidence = 0.79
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
