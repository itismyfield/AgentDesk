import assert from 'node:assert/strict'
import { mkdtempDisposableSync } from 'node:fs'
import { hostname, tmpdir } from 'node:os'
import { join } from 'node:path'
import { test, type TestContext } from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { AudioPacket, AudioReceiveStream, EndBehaviorType, SpeakingMap, VoiceConnectionStatus } from '@discordjs/voice'
import { Decoder, Encoder } from '@evan/opus'
import type { GatewayReceivePayload } from 'discord-api-types/v10'
import { ttsFrameBytes } from '../src/model_config.ts'
import type { VoiceEvent } from '../src/events.ts'
import { roundtrip, startVoice, type Transport } from '../src/gateway.ts'

function fixture(t: TestContext, allowSend = true) {
  t.mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_000 })
  const state = mkdtempDisposableSync(join(tmpdir(), 'voice-'))
  t.after(() => state.remove())
  const events: VoiceEvent[] = []
  const sent: Buffer[] = []
  const stops: number[] = []
  const requests: (number | string | null)[] = []
  let receive: (packet: GatewayReceivePayload) => void
  let ready: () => void, connecting: () => void, serverReconnect: () => void
  let speaking: SpeakingMap
  const streams = new Map<string, AudioReceiveStream>()
  const transport: Transport = {
    stateDir: state.path,
    open(onPacket) {
      receive = onPacket
      return {
        send(packet) {
          if (packet.op === 1) setTimeout(() => onPacket({ op: 11, d: undefined, s: null, t: null }), 0)
          else requests.push(packet.op === 4 ? packet.d.channel_id : packet.op)
          return true
        },
        close() {},
      }
    },
    join(options, status) {
      const adapter = options.adapterCreator({
        onVoiceStateUpdate() {},
        onVoiceServerUpdate() {},
        destroy() {},
      })
      const update = (channel_id: string | null) => adapter.sendPayload({
        op: 4, d: { channel_id, guild_id: options.guildId, self_deaf: options.selfDeaf, self_mute: options.selfMute },
      })
      update(options.channelId)
      ready = () => status(VoiceConnectionStatus.Ready)
      connecting = () => status(VoiceConnectionStatus.Connecting)
      serverReconnect = () => {
        status(VoiceConnectionStatus.Signalling)
        status(update(options.channelId) ? VoiceConnectionStatus.Connecting : VoiceConnectionStatus.Disconnected)
      }
      speaking = new SpeakingMap()
      streams.clear()
      return {
        receiver: {
          speaking,
          subscribe(id) {
            const stream = new AudioReceiveStream({ end: { behavior: EndBehaviorType.Manual } })
            streams.set(id, stream)
            return stream
          },
        },
        send(opus) {
          if (allowSend) sent.push(opus)
          return allowSend
        },
        stop() { stops.push(sent.length) },
        destroy() { update(null); adapter.destroy() },
      }
    },
  }
  const env = { VOICE_HOST: hostname(), DISCORD_BOT_TOKEN: 'fixture', VOICE_GUILD_ID: '1', VOICE_CHANNEL_ID: '2' }
  const enabled = { ...env, VOICE_ENABLED: '1' }
  const run = (on = true) => startVoice(on ? enabled : env, e => events.push(e), transport)
  function dispatch(type: string, data: object) {
    receive({ op: 0, t: type, s: 1, d: data } as GatewayReceivePayload)
  }
  function hello() { receive({ op: 10, s: null, t: null, d: { heartbeat_interval: 60_000 } }) }
  function joinRoom() {
    hello()
    dispatch('READY', { user: { id: 'bot' } })
    dispatch('GUILD_CREATE', { id: '1', voice_states: [] })
    ready()
  }
  return {
    enter: (extra: object, prepare: Parameters<typeof startVoice>[4]) => startVoice({ ...enabled, ...extra }, e => events.push(e), transport, undefined, prepare)!,
    run, hello, dispatch, events, requests, sent, stops,
    connect() {
      const call = run()!
      t.after(() => call.leave())
      joinRoom()
      return call
    },
    probe(collect: Parameters<typeof roundtrip>[1]) {
      const finish = roundtrip(enabled, collect, transport)!
      t.after(finish)
      joinRoom()
    },
    quiet(id: string) { speaking.emit('end', id) },
    connecting() { connecting() },
    serverReconnect() { serverReconnect() },
    ready() { ready() },
    rejoin() {
      dispatch('VOICE_STATE_UPDATE', { guild_id: '1', user_id: 'bot', channel_id: null })
      ready()
    },
    speak(id: string, opus?: Buffer) {
      speaking.emit('start', id)
      if (opus) streams.get(id)?.push(new AudioPacket(opus, 0, 0, 1))
    },
  }
}

function tone(sign = 1) {
  const pcm = new Int16Array(960 * 2)
  for (let i = 0; i < pcm.length; i++) pcm[i] = sign * 12000 * Math.sin(Math.floor(i / 2) / 10)
  return Buffer.from(new Encoder().encode(Buffer.from(pcm.buffer)))
}

test('voice_owner_is_called_by_the_name_discord_gives', async t => {
  const user = { id: '9', username: 'otter9', global_name: '수달' }
  for (const [member, expected] of [[{ nick: '북문지기', user }, '북문지기'], [{ user }, '수달'], [{ user: { ...user, global_name: null } }, 'otter9'], [undefined, undefined]] as const)
    for (const late of [false, true]) await t.test(`${expected} ${late}`, async child => {
      const f = fixture(child), names: (string | undefined)[] = []
      const call = f.enter({ VOICE_OWNER_ID: '9' }, async (_, name) => { names.push(name) })
      child.after(() => call.leave())
      const state = { guild_id: '1', user_id: '9', channel_id: '2', member }
      f.hello()
      f.dispatch('READY', { user: { id: 'bot' } })
      f.dispatch('GUILD_CREATE', { id: '1', channels: [{ id: '2', type: 2 }], voice_states: late ? [] : [state] })
      if (late) f.dispatch('VOICE_STATE_UPDATE', state)
      assert.deepEqual(names, [expected])
    })
})

test('voice_gateway_roundtrip', async t => {
  const f = fixture(t)
  const call = f.connect()
  const packet = tone()
  f.speak('bot', packet)
  f.speak('one', packet)
  const other = tone(-1)
  f.speak('two', other)
  await setImmediate()
  const frames = f.events.filter(e => e.type === 'frame')
  assert.deepEqual(frames.map(e => e.userId), ['one', 'two'])
  assert.deepEqual(f.events.flatMap(e => e.type === 'speechStart' ? [e.userId] : []), ['one', 'two'])
  assert.equal(frames[0].pcm16.length, 640)
  assert.ok(frames[0].pcm16.some(Boolean))
  assert.deepEqual(frames[1].pcm16, Buffer.from(new Decoder({ channels: 1, sample_rate: 16000 }).decode(other)))
  assert.notDeepEqual(frames[1].pcm16, frames[0].pcm16)
  f.quiet('one')
  f.quiet('two')
  call.play({ ...frames[0], microphone: true })
  t.mock.timers.tick(160)
  const output = new Decoder({ channels: 2, sample_rate: 48000 }).decode(f.sent[0])
  assert.equal(output.byteLength, 3840)
  assert.ok(output.some(Boolean))
  assert.ok(f.events.some(e => e.type === 'playbackStopped' && e.userId === 'one' && e.reason === 'finished'))
  assert.deepEqual(f.events.filter(e => e.type === 'playbackProgress').map(e => e.acceptedBytes), [640])
  call.play({ ...frames[0], microphone: true })
  call.stopPlayback()
  f.speak('one', Buffer.from([0xf8, 0xff, 0xfe]))
  await setImmediate()
  f.quiet('one')
  const count = f.sent.length
  t.mock.timers.tick(6000)
  assert.equal(f.sent.length, count)
  assert.ok(!f.events.some(e => e.type === 'reconnecting'))
  assert.ok(f.events.some(e => e.type === 'playbackStopped' && e.reason === 'interrupted'))
})

test('voice_gateway_probe_reports_only_aggregate_send_failure', async t => {
  const f = fixture(t, false)
  const reports: unknown[] = []
  f.probe(report => reports.push(report))
  f.speak('one', tone())
  await setImmediate()
  f.quiet('one')
  t.mock.timers.tick(20)
  assert.deepEqual(reports, [{
    sent: false, latencyMs: null, errors: { negotiation: 0, receive: 0, send: 1, reconnect: 0 },
  }])
  assert.equal(f.requests.at(-1), null)
  assert.equal(f.events.filter(e => e.type === 'playbackProgress').length, 0)
})

test('voice_gateway_quiet_recovery_resets_only_stable_connections', async t => {
  const joined = (f: ReturnType<typeof fixture>) => f.events.filter(e => e.type === 'joined')
  const fatal = (f: ReturnType<typeof fixture>) => f.events.filter(e => e.type === 'error' && e.fatal)
  const identified = (f: ReturnType<typeof fixture>) => f.requests.filter(request => request === 2).length
  await t.test('five quiet connections recover and stay Ready', child => {
    const f = fixture(child), call = f.connect()
    for (let i = 0; i < 5; i++) {
      if (i % 2 === 0) f.connecting()
      else f.serverReconnect()
      f.ready()
      child.mock.timers.tick(20_001)
      assert.equal(joined(f).length, i + 2)
      assert.deepEqual(fatal(f), [])
    }
    assert.equal(identified(f), 1)
    assert.equal(f.events.filter(e => e.type === 'frame').length, 0)
    call.leave()
  })
  await t.test('rapid reconnects still stop after three', child => {
    const f = fixture(child)
    f.connect()
    for (let i = 0; i < 3; i++) {
      f.connecting()
      f.ready()
      child.mock.timers.tick(10_000)
    }
    f.connecting()
    f.ready()
    assert.equal(joined(f).length, 4)
    assert.deepEqual(fatal(f), [{ type: 'error', stage: 'reconnect', fatal: true, generation: 4 }])
    assert.equal(identified(f), 1)
  })
  await t.test('a decode stall survives later quiet connection reconnects', child => {
    const f = fixture(child)
    f.connect()
    f.speak('one')
    child.mock.timers.tick(6000)
    f.rejoin()
    child.mock.timers.tick(20_001)
    for (let i = 0; i < 2; i++) {
      f.connecting()
      f.ready()
      child.mock.timers.tick(20_001)
    }
    f.connecting()
    f.ready()
    assert.equal(joined(f).length, 4)
    assert.deepEqual(fatal(f), [{ type: 'error', stage: 'reconnect', fatal: true, generation: 4 }])
    assert.equal(identified(f), 1)
  })
  await t.test('send failures preserve the quiet recovery limit', async child => {
    await child.test('five stable recoveries survive send failures', test => {
      const f = fixture(test, false), call = f.connect()
      for (let i = 0; i < 5; i++) {
        if (i % 2 === 0) f.connecting()
        else f.serverReconnect()
        f.ready()
        assert.equal(joined(f).length, i + 2)
        const generation = joined(f).at(-1)!.generation
        assert.equal(call.play({ userId: 'one', generation, pcm16: Buffer.alloc(ttsFrameBytes) }), true)
        test.mock.timers.tick(20)
        assert.equal(f.events.filter(e => e.type === 'error' && e.stage === 'send' && !e.fatal && e.generation === generation).length, 1)
        test.mock.timers.tick(20_001)
        assert.deepEqual(fatal(f), [])
      }
      assert.equal(identified(f), 1)
      assert.equal(f.events.filter(e => e.type === 'frame').length, 0)
      call.leave()
    })
    await child.test('rapid reconnects with send failures still stop after three', test => {
      const f = fixture(test, false), call = f.connect()
      for (let i = 0; i < 3; i++) {
        f.connecting()
        f.ready()
        assert.equal(joined(f).length, i + 2)
        const generation = joined(f).at(-1)!.generation
        assert.equal(call.play({ userId: 'one', generation, pcm16: Buffer.alloc(ttsFrameBytes) }), true)
        test.mock.timers.tick(20)
        assert.equal(f.events.filter(e => e.type === 'error' && e.stage === 'send' && !e.fatal && e.generation === generation).length, 1)
        test.mock.timers.tick(10_000)
        assert.deepEqual(fatal(f), [])
      }
      f.serverReconnect()
      f.ready()
      assert.equal(joined(f).length, 4)
      assert.deepEqual(fatal(f), [{ type: 'error', stage: 'reconnect', fatal: true, generation: 4 }])
      assert.equal(identified(f), 1)
    })
  })
  await t.test('leaving before stability prevents late events', child => {
    const f = fixture(child), call = f.connect()
    f.connecting()
    f.ready()
    child.mock.timers.tick(19_999)
    call.leave()
    const before = f.events.length
    child.mock.timers.tick(20_001)
    f.ready()
    assert.equal(f.events.length, before)
    assert.deepEqual(fatal(f), [])
    assert.equal(identified(f), 1)
  })
  await t.test('a reconnect that never reaches Ready still expires', child => {
    const f = fixture(child)
    f.connect()
    f.connecting()
    child.mock.timers.tick(19_999)
    assert.deepEqual(fatal(f), [])
    child.mock.timers.tick(1)
    assert.deepEqual(fatal(f), [{ type: 'error', stage: 'reconnect', fatal: true, generation: 1 }])
    assert.equal(joined(f).length, 1)
    assert.equal(identified(f), 1)
  })
})

test('voice_gateway_stalled_dave_rejoins_three_times_without_identifying_again', async t => {
  const f = fixture(t)
  const call = f.connect()
  t.mock.timers.tick(6000)
  assert.deepEqual(f.requests, [2, '2'])
  for (let i = 0; i < 4; i++) {
    f.speak('one', Buffer.from([0xf8, 0xff, 0xfe]))
    await setImmediate()
    t.mock.timers.tick(5999)
    assert.equal(f.requests.at(-1), '2')
    t.mock.timers.tick(1)
    assert.equal(f.requests.at(-1), null)
    if (i < 3) {
      f.rejoin()
      t.mock.timers.tick(20_001)
      assert.equal(call.play({ userId: 'one', generation: 1, pcm16: Buffer.alloc(640) }), false)
    }
  }
  assert.deepEqual(f.requests, [2, '2', null, '2', null, '2', null, '2', null])
  assert.deepEqual(f.events.filter(e => e.type === 'joined').map(e => e.generation), [1, 2, 3, 4])
  assert.ok(f.events.some(e => e.type === 'error' && e.stage === 'reconnect' && e.fatal))
  assert.equal(call.play({ userId: 'one', generation: 1, pcm16: Buffer.alloc(640) }), false)
})

test('voice_gateway_decoded_rejoins_reset_the_limit', async t => {
  const f = fixture(t)
  f.connect()
  for (let i = 0; i < 4; i++) {
    f.speak('one')
    t.mock.timers.tick(6000)
    f.rejoin()
    f.speak('one', tone())
    await setImmediate()
    f.quiet('one')
  }
  assert.deepEqual(f.events.filter(e => e.type === 'frame').map(e => e.generation), [2, 3, 4, 5])
  assert.equal(f.requests.filter(request => request === 2).length, 1)
})

test('voice_gateway_opt_in_and_rolling_identify_limit', t => {
  const f = fixture(t)
  assert.equal(f.run(false), undefined)
  for (let i = 0; i < 21; i++) {
    const call = f.run()!
    f.hello()
    call.leave()
  }
  assert.equal(f.requests.length, 20)
  assert.ok(f.events.some(e => e.type === 'error' && e.stage === 'negotiation' && e.fatal))
  t.mock.timers.tick(86_400_000)
  const next = f.run()!
  f.hello()
  assert.equal(f.requests.length, 21)
  next.leave()
})

test('voice_two_node_call', t => {
  const f = fixture(t)
  const first = f.run()!
  f.hello()
  f.dispatch('READY', { user: { id: 'bot' } })
  f.dispatch('GUILD_CREATE', { id: '1', voice_states: [{ user_id: 'bot', channel_id: '2' }] })
  assert.deepEqual(f.requests, [2])
  first.leave()
  const second = f.connect()
  const state = { guild_id: '1', user_id: 'bot', channel_id: '2' }
  f.dispatch('VOICE_STATE_UPDATE', { ...state, session_id: 'local' })
  f.dispatch('VOICE_STATE_UPDATE', { ...state, session_id: 'remote' })
  assert.ok(f.events.some(e => e.type === 'left'))
  assert.equal(second.play({ userId: 'one', generation: 1, pcm16: Buffer.alloc(640) }), false)
  assert.deepEqual(f.requests, [2, 2, '2'])
})

test('voice gateway sends native 24 kHz TTS frames directly and reports source-byte progress', t => {
  const f = fixture(t)
  const call = f.connect()
  const pcm16 = Buffer.alloc(ttsFrameBytes * 2)
  for (let i = 0; i < pcm16.length / 2; i++) pcm16.writeInt16LE(Math.floor(8000 * Math.sin(i / 11)), i * 2)
  assert.equal(call.play({ userId: 'one', generation: 1, pcm16, stream: 'chunk' }), true)
  t.mock.timers.tick(40)
  assert.equal(f.sent.length, 2)
  assert.deepEqual(f.events.filter(e => e.type === 'playbackProgress').map(e => e.acceptedBytes), [ttsFrameBytes, ttsFrameBytes * 2])
  assert.equal(new Decoder({ channels: 2, sample_rate: 48000 }).decode(f.sent[0]).byteLength, 3840)
  assert.equal(call.play({ userId: 'one', generation: 1, pcm16: Buffer.alloc(0), stream: 'end' }), true)
  t.mock.timers.tick(120)
  assert.equal(f.sent.length, 7)
  assert.equal(f.events.filter(e => e.type === 'playbackStopped' && e.reason === 'finished').length, 2)
})

test('voice gateway keeps speaking and one Opus stream until the streamed sentence ends', t => {
  const f = fixture(t)
  const call = f.connect()
  const half = ttsFrameBytes * 2, pcm16 = Buffer.alloc(half * 2)
  for (let i = 0; i < pcm16.length / 2; i++) pcm16.writeInt16LE(Math.floor(8000 * Math.sin(i / 11)), i * 2)
  pcm16.copy(pcm16, half - 2, half, half + 2)
  const play = (part: Buffer, stream?: 'chunk' | 'end') => call.play({ userId: 'one', generation: 1, pcm16: part, stream })
  assert.equal(play(pcm16.subarray(0, half), 'chunk'), true)
  t.mock.timers.tick(40)
  assert.deepEqual(f.stops, [])
  assert.equal(play(pcm16.subarray(half), 'chunk'), true)
  t.mock.timers.tick(40)
  assert.deepEqual(f.stops, [])
  assert.equal(play(Buffer.alloc(0), 'end'), true)
  t.mock.timers.tick(120)
  assert.deepEqual(f.stops, [9])
  const streamed = f.sent.splice(0)
  assert.equal(play(pcm16), true)
  t.mock.timers.tick(200)
  assert.deepEqual(streamed, f.sent)
  assert.equal(play(pcm16.subarray(0, half), 'chunk'), true)
  t.mock.timers.tick(40)
  call.stopPlayback()
  assert.deepEqual(f.stops, [9, 9, 11])
})
