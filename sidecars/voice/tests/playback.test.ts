import assert from 'node:assert/strict'
import { test } from 'node:test'
import { playback, clip } from '../bench/playback.ts'
import { phrases } from '../src/fillers.ts'

test('voice_filler_timing', t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  const f = playback()
  for (const group of ['check', 'think', 'task'] as const) {
    const heard = []
    for (const _ of phrases[group]) {
      f.player.begin(group)
      f.send(1)
      heard.push(f.heard.at(-1))
    }
    assert.equal(new Set(heard).size, phrases[group].length)
  }
  const count = f.heard.length
  t.mock.timers.tick(1499)
  f.send(1)
  assert.equal(f.heard.length, count)
  t.mock.timers.tick(1)
  f.send(1)
  assert.equal(f.heard.length, count + 1)
  t.mock.timers.tick(7999)
  f.send(1)
  assert.equal(f.heard.length, count + 1)
  t.mock.timers.tick(1)
  f.send(1)
  assert.notEqual(f.heard.at(-2), f.heard.at(-1))
  t.mock.timers.tick(16000)
  f.send(1)
  assert.equal(f.heard.length, count + 2)
  f.player.begin('check').say(clip('답이야.', 90))
  f.send(2)
  assert.deepEqual(f.heard.slice(-2), [1, 90])
  f.player.begin('stop')
  t.mock.timers.tick(12000)
  f.send(1)
  assert.equal(f.heard.at(-1), 90)
})

test('voice_interruption', t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'] })
  const f = playback()
  const turn = f.player.begin()
  turn.say(clip('지금 확인하는 중이야.', 1, 2, 3, 4, 5, 6))
  for (const transcript of ['응', '', '지금 확인하는 중이야!', '지금 확인하는 중이야아']) {
    f.send(1)
    f.player.pause()
    f.send(5)
    assert.notEqual(f.player.resolve(transcript, 240), 'request')
  }
  f.send(1)
  f.player.pause()
  assert.equal(f.player.resolve('멈춰', 180), 'stop')
  turn.say(clip('늦은 답', 7))
  f.send(10)
  assert.deepEqual(f.heard, [1, 2, 3, 4, 5])
  const next = f.player.begin('think')
  f.player.pause()
  assert.equal(f.player.resolve('응, 다른 일부터 해줘', 1300), 'request')
  next.say(clip('이미 끝난 답', 8))
  t.mock.timers.tick(12000)
  f.send(5)
  assert.equal(f.heard.at(-1), 5)
})

test('voice_heard_history', () => {
  const f = playback()
  const turn = f.player.begin()
  turn.say(clip('확인했어.', 1))
  turn.say({ ...clip('두 건 남았어.', 2, 3, 4), marks: [{ bytes: 1280, end: 3 }] })
  f.send(3)
  f.player.pause()
  f.player.resolve('이제 다른 것 볼게', 1100)
  assert.deepEqual(f.player.history, ['확인했어.', '두 건'])
  const last = f.player.begin()
  assert.deepEqual(last.history, ['확인했어.', '두 건'])
  last.say(clip('보내기 전', 5))
  f.player.event({ type: 'left', generation: 1 })
  last.say(clip('나간 뒤', 6))
  f.send(5)
  assert.deepEqual(f.heard, [1, 2, 3])
  assert.deepEqual(f.player.history, ['확인했어.', '두 건'])
})
