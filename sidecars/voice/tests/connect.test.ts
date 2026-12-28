import { test, type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import { chmodSync, mkdtempDisposableSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setImmediate } from 'node:timers/promises'
import { randomUUID } from 'node:crypto'
import { DatabaseSync } from 'node:sqlite'
import { openVoiceDb, prune, VoiceBudget } from '../src/budget.ts'
import { connectVoice, voiceAuthority } from '../src/connect.ts'
import { modelConfig, ttsFrameBytes } from '../src/model_config.ts'
import { voiceTransport } from '../src/transport.ts'
import { talk } from './talk.ts'

const snow = (n: number) => String((BigInt(Date.now() - 1420070400000 + 1000) << 22n) + BigInt(n))
const owner = snow(1), channel = snow(2), parent = snow(3), message = snow(4)
const turn = (id: string) => `discord:${channel}:${id}`
const origin = (id: string) => `dlg:${turn(id)}#delivered`

async function room(t: TestContext, prepare?: (file: string) => void) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 10) })
  const dir = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  t.after(() => dir.remove())
  prepare?.(join(dir.path, 'voice.sqlite'))
  const posts: { bot: string; content: string; channel_id: string }[] = [], spoken: string[] = []
  const cancels: unknown[] = [], closed: string[] = [], classified: string[] = [], played: string[] = []
  const state = {
    allowed: true, authority: () => new AbortController().signal, answer: 'research', confidence: 1, text: '', asr: 1 as number | null, ended: true, active: '', background: false,
    decision: {} as Record<string, unknown>, failedSend: '', pending: false, approvals: 0,
    reply: '테스트 대답.', voice: 'Kore', chatTtsFailure: false, answerStatus: 0, ttsStatus: 0, rejectTtsFor: '', rejection: Promise.resolve(), posting: Promise.resolve(), asked: [] as string[], contexts: [] as { request: string; conversation: { role: string; text: string }[]; uncertain_intent?: string }[], decisionFailure: false, changeDuringClassification: '', results: new Map<string, object>(), transcripts: [] as object[], failures: 0,
  }
  let key = '', playing = 0
  async function api(path: string, init: RequestInit) {
    const body = init.body && JSON.parse(String(init.body))
    const url = new URL(path, 'http://localhost')
    if (url.pathname === '/api/decision') {
      classified.push(body.state.utterance)
      if (state.decisionFailure) throw new Error()
      if (state.changeDuringClassification) state.active = state.changeDuringClassification
      return Response.json({ answer: state.answer, confidence: state.confidence })
    }
    if (path === '/api/discord/send') {
      posts.push(body)
      await state.posting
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
      api, config: modelConfig({ voice: state.voice }), budget: new VoiceBudget(db), authorized: () => state.allowed, authority: () => state.authority(),
      failed() { state.failures++ },
      call: { leave() {}, stopPlayback() { playing = 0 }, play(frame) { played.push(frame.pcm16.toString('utf16le')); playing = frame.pcm16.length; return true } },
      async *interaction(path, body, signal) {
        const failure = body.response_format.type === 'text' ? state.answerStatus : state.ttsStatus
        if (failure) return yield* voiceTransport(async () => new Response(null, { status: failure })).interaction(path, body, signal)
        if (body.response_format.type === 'text') { assert.deepEqual(body.tools, []); state.contexts.push(JSON.parse(body.input)); state.asked.push(state.contexts.at(-1)!.request); yield { type: 'text', text: state.reply } }
        else {
          spoken.push(body.input)
          if (body.input === state.rejectTtsFor) {
            await state.rejection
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
    db, state, posts, cancels, closed, classified, spoken, played, commands: () => posts.filter(x => x.bot === 'command'),
    async say(text: string, userId = owner, interrupt = false) {
      if (!interrupt) await this.drain()
      state.text = text
      await session.receive({ type: 'frame', userId, generation: 1, pcm16: Buffer.alloc(640, 12) })
      t.mock.timers.tick(1000)
      await setImmediate()
    },
    async drain() { while (playing) { await this.progress(playing); await this.finishClip() } },
    async poll() { await session.poll(); await setImmediate() },
    async arrival() {
      await session.receive({ type: 'participant', generation: 1, userId: snow(10), present: true })
    },
    async progress(bytes: number) {
      await session.receive({ type: 'playbackProgress', generation: 1, userId: owner, acceptedBytes: bytes })
    },
    async finishClip() {
      playing = 0
      await session.receive({ type: 'playbackStopped', generation: 1, userId: owner, reason: 'finished' })
    },
    async leave() { await session.receive({ type: 'left', generation: 1 }); await setImmediate() },
    async restart() { session = await start() },
    suspend() { session.suspend() },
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
  await f.say(f.played[1], owner, true)
  await f.say('외부로 보내지 마', snow(8))
  assert.equal(f.spoken.length, before)
  f.state.asr = 0.5
  await f.say('반복')
  await f.say('반복')
  assert.equal(f.spoken.length, before + 1)
  assert.equal(f.played.filter(text => /잘 못 들었어/.test(text)).length, 2)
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
  assert.equal(f.spoken.filter(x => x === '찾아볼게.').length, 1)
  await f.progress(Buffer.byteLength('찾아볼게.', 'utf16le'))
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
  assert.equal(f.played.at(-1), '지금 확인된 작업은 없어.')
  await f.progress(2)
  await f.leave()
  const log = f.db.prepare("SELECT transcript FROM recent_voice_log WHERE speaker='assistant'")
  assert.deepEqual(log.all().map(r => r.transcript).slice(1), ['지금 작업이 돌고 있어.'])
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
  f.state.reply = '무엇을 원하는지 알려 줘.'
  const clarified = /무엇을 원하는지/
  const hear = async (text: string, reply = clarified) => {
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
  f.state.answer = 'chat'
  await hear('응')
  assert.equal(f.state.contexts.at(-1)!.request, '응')
  f.state.answer = 'not_for_me'
  f.state.confidence = 0.99
  const n = f.state.contexts.length
  await f.say('다른 사람에게 하는 말')
  assert.equal(f.state.contexts.length, n)
  f.state.confidence = 0.6
  f.state.answer = 'status'
  await hear('내 목소리 들려?')
  f.state.confidence = 0.7
  await hear('배포 상태 알려줘', /돌고 있어/)
  f.state.confidence = 0.6
  f.state.answer = 'work'
  await hear('그거 합쳐 줘')
  await hear('그거 합쳐 달라고')
  for (const answer of ['work', 'research', 'stop', 'approval', 'stop_speaking']) {
    f.state.answer = answer
    f.state.confidence = answer === 'stop_speaking' ? 0.4 : 0.6
    await hear('그거 합쳐 줘')
    assert.equal(f.state.contexts.at(-1)!.uncertain_intent, answer)
  }
  f.state.confidence = 1
  f.state.decisionFailure = true
  await hear('보고서 찾아줘')
  assert.equal(f.state.contexts.at(-1)!.uncertain_intent, 'unknown')
  f.state.ttsStatus = 429
  await f.say('확실하지 않은 말')
  f.state.ttsStatus = 0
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
  f.state.reply = '무엇을 멈출까?'
  await f.progress(2)
  await f.say('멈춰', owner, true)
  assert.match(f.played.at(-1)!, /무엇을 멈출까/)
  assert.deepEqual(f.cancels, [])
  await f.finishClip()
  assert.equal(f.db.prepare("SELECT count(*) AS count FROM voice_log WHERE speaker='assistant' AND transcript='테스트 대답.'").get()!.count, 0)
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
    if (setup.rejectTtsFor !== running)
      assert.deepEqual(f.db.prepare('SELECT requests, rejected, audio FROM voice_answers').all().map(row => ({ ...row })), [{ requests: requested.length, rejected: 1, audio: 'rate-limit' }])
    assert.equal(f.db.prepare('SELECT sum(micros) AS cost FROM voice_usage WHERE limited=1').get()!.cost, 0)
  })
})

test('voice_rejected_result_that_is_already_in_the_room_is_not_posted_again', async t => {
  const f = await room(t)
  await f.say('보고서 찾아줘')
  const before = f.posts.length
  f.state.rejectTtsFor = '조회 완료.'
  f.result(message, '조회 완료.')
  for (let i = 0; i < 2; i++) { await f.poll(); t.mock.timers.tick(1000); await setImmediate() }
  assert.equal(f.spoken.filter(x => x === '조회 완료.').length, 1)
  assert.equal(f.posts.length, before)
})

test('voice_rejected_progress_notice_is_not_posted', async t => {
  const f = await room(t)
  Object.assign(f.state, { active: message, rejectTtsFor: '지금 작업이 돌고 있어.' })
  await f.drain()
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
    old.exec('CREATE TABLE voice_timing(ref TEXT PRIMARY KEY, first_text_ms REAL, first_clip_ms REAL, created INTEGER) STRICT')
    chmodSync(file, 0o600)
  })
  f.state.answer = 'chat'
  await f.say('안녕')
  assert.equal(f.db.prepare('SELECT requests FROM voice_answers').get()?.requests, 1)
})

test('voice_answer_is_read_in_one_piece_when_short_or_when_one_synthesis_is_left_this_minute', async t => {
  const f = await room(t), long = '하나야. 둘이야. 셋이야.'
  f.state.answer = 'chat'
  async function pieces(reply: string) {
    const before = f.spoken.length
    f.state.reply = reply
    await f.say('이야기해 줘')
    return f.spoken.slice(before)
  }
  assert.deepEqual(await pieces('하나야. 둘이야.'), ['하나야. 둘이야.'])
  for (let i = 0; i < 2; i++) assert.deepEqual(await pieces(long), ['하나야. ', '둘이야. 셋이야.'])
  await pieces('하나야.')
  assert.equal(f.spoken.length, 9)
  assert.deepEqual(await pieces(long), [long])
  t.mock.timers.tick(60_000)
  assert.deepEqual(await pieces(long), ['하나야. ', '둘이야. 셋이야.'])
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

test('voice_fixed_phrases_are_synthesized_once_per_voice', async t => {
  const f = await room(t), phrase = '찾아볼게.'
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

const said = (r: Awaited<ReturnType<typeof talk>>) => r.sounds.filter(s => s.done && !s.text.includes('30일')).map(s => s.text.trim())
const question = { id: 'Q', at: 3, length: 1, text: '간식은 사과야. 확인해 줘.', intent: 'chat' }
const ahead = '간식은 사과로 정했어.'

test('voice_reply_survives_a_murmur_a_cough_and_side_talk_and_resumes_where_it_paused', async () => {
  const long = '간식은 사과로 정했고 같이 먹을 우유와 물도 챙겨 두면 좋겠어.'
  for (const [text, intent, limit] of [['알았어.', 'not_for_me', 1300], ['', 'not_for_me', 1300], ['민수야, 너는 남문에서 기다릴래?', 'not_for_me', 1600]] as const) {
    for (const at of [6, 9]) {
      const r = await talk([{ ...question, reply: () => long }, { id: 'M', at, length: 0.4, text, intent }], 22)
      assert.deepEqual(said(r), [long], `${text} at ${at}`)
      const parts = r.sounds.filter(s => s.text === long)
      assert.equal(parts.reduce((ms, s) => ms + s.to - s.from + 20, 0), long.length * 100)
      if (at === 9) assert.ok(parts.length === 2 && parts[1].from - 9400 <= limit, `resumed after ${parts[1]?.from - 9400}ms`)
      assert.deepEqual([r.posts, r.cancels, r.decisions], [[], [], []])
    }
  }
})

test('voice_question_before_the_reply_is_heard_keeps_both_answers_in_order', async () => {
  const next = { id: 'N', length: 1, text: '색깔만.', intent: 'chat', reply: () => '빨간색이야.' }
  for (const [at, decideMs] of [[5.2, 300], [7, 300], [5.2, 4000]]) {
    const r = await talk([{ ...question, decideMs, reply: () => ahead }, { ...next, at }], 22)
    assert.deepEqual(said(r).join(' '), ahead + ' 빨간색이야.', `asked at ${at}, first decision ${decideMs}ms`)
  }
})

test('voice_stop_speaking_drops_the_reply_and_leaves_the_running_work_alone', async () => {
  const r = await talk([{ ...question, reply: () => ahead.repeat(4) }, { id: 'H', at: 9, length: 1, text: '그만 읽어. 일은 건드리지 마.', intent: 'stop_speaking' }], 22)
  assert.ok(r.sounds.every(s => s.to < 9100 || !s.text.includes(ahead)))
  assert.deepEqual([said(r), r.cancels], [[], []])
})

test('voice_follow_up_is_answered_from_what_was_said_and_heard_in_this_call', async () => {
  const filler = Array.from({ length: 12 }, (_, i) => ({ id: 'F' + i, at: 13 + i * 10, length: 1, text: `${i}번 이야기 ${'가'.repeat(400)}`, intent: 'chat', reply: () => '응.' }))
  const r = await talk([{ ...question, text: '연습할 말은 살구색 우산이야.', reply: () => '좋아, 외웠어.' }, ...filler,
    { id: 'R', at: 140, length: 1, text: '아까 색깔이 뭐였지?', intent: 'chat', reply: input => {
      const { conversation = [] } = JSON.parse(input) as { conversation?: { role: string; text: string }[] }
      const known = conversation.some(x => x.role === 'user' && x.text.includes('살구색')) && conversation.some(x => x.role === 'assistant' && x.text.includes('외웠어'))
      return known && !/30일|돌고 있어/.test(JSON.stringify(conversation)) ? '살구색이야.' : '모르겠어.'
    } }], 150)
  assert.equal(said(r).at(-1), '살구색이야.')
  assert.equal(r.timing.length, 14)
  assert.ok(r.timing.every(row => Number(row.first_text_ms) >= 0 && Number(row.first_clip_ms) >= Number(row.first_text_ms)))
})

test('voice_waiting_decision_blocks_new_work_but_not_talk_and_spoken_approval_creates_nothing', async () => {
  const r = await talk([{ id: 'A', at: 3, length: 1, text: '승인할게.', intent: 'approval' },
    { id: 'W', at: 10, length: 1, text: '초안을 지워 줘.', intent: 'work' },
    { id: 'T', at: 20, length: 1, text: '지운 거야, 기다리는 거야?', intent: 'chat', reply: input => input.includes('초안을 지워 줘') ? '아직 기다리고 있어.' : '모르겠어.' },
    { id: 'N', at: 30, length: 1, text: '참가비도 결제해 줘.', intent: 'work' }], 40)
  assert.deepEqual(r.decisions.map(d => String(d.context).split('\n')[1]), ['초안을 지워 줘.'])
  assert.ok(said(r).includes('아직 기다리고 있어.'))
  assert.equal(r.posts.filter(p => p.bot === 'command').length, 0)
})

test('voice authority transient failure pauses requests, recovers, and expires only at its deadline', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  let verdict: boolean | undefined = true, paused = 0, lost = 0
  const authority = voiceAuthority(async () => {
    if (verdict === undefined) throw new Error('unavailable')
    return verdict
  }, () => { paused++ }, () => { lost++ })
  t.after(authority.close)
  const before = authority.signal
  verdict = undefined
  assert.equal(await authority.check(), false)
  assert.ok(before.aborted)
  assert.equal(lost, 0)
  t.mock.timers.tick(119_999)
  verdict = true
  assert.equal(await authority.check(), true)
  assert.notEqual(authority.signal, before)
  assert.equal(authority.signal.aborted, false)
  t.mock.timers.tick(1)
  assert.equal(lost, 0)
  verdict = undefined
  assert.equal(await authority.check(), false)
  t.mock.timers.tick(119_999)
  assert.equal(await authority.check(), false)
  assert.equal(lost, 0)
  t.mock.timers.tick(1)
  assert.equal(lost, 1)
  assert.equal(paused, 2)
  verdict = true
  assert.equal(await authority.check(), false)
  const revoked = voiceAuthority(async () => false, () => {}, () => { lost++ })
  assert.equal(await revoked.check(), false)
  assert.equal(revoked.signal.aborted, true)
  assert.equal(lost, 2)
})

test('voice paused authority does not submit, transcribe externally, or destroy the call', async t => {
  const f = await room(t)
  let available = true, lost = 0
  const permission = voiceAuthority(async () => {
    if (!available) throw new Error('temporary restart')
    return true
  }, f.suspend, () => { lost++ })
  t.after(permission.close)
  f.state.authority = () => permission.signal
  available = false
  assert.equal(await permission.check(), false)
  await f.say('보류된 요청')
  assert.deepEqual(f.classified, [])
  assert.deepEqual(f.posts, [])
  assert.deepEqual(f.cancels, [])
  assert.equal(f.state.approvals, 0)
  available = true
  assert.equal(await permission.check(), true)
  f.state.answer = 'chat'
  await f.say('이어지는 대화')
  assert.deepEqual(f.state.asked, ['이어지는 대화'])
  assert.equal(lost, 0)
})
