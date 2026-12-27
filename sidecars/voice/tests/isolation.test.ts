import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtempDisposableSync, readFileSync, readdirSync } from 'node:fs'
import { hostname, tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import { VoiceStore } from '../src/store.ts'

const storeUrl = new URL('../src/store.ts',import.meta.url).href
const budgetUrl = new URL('../src/budget.ts',import.meta.url).href
const mainUrl = fileURLToPath(new URL('../src/main.ts',import.meta.url))
const pcm = Buffer.from('fictional-pcm-data-not-a-recording-'.repeat(40))

test('voice_audio_never_persisted and voice_kill_keeps_text (isolated processes)', {timeout:10000}, async t => {
  using dir = mkdtempDisposableSync(join(tmpdir(),'voice-isolation-'))
  const voice = spawn(process.execPath,['--input-type=module','-e',`
    import { VoiceStore } from ${JSON.stringify(storeUrl)};
    import { VoiceBudget } from ${JSON.stringify(budgetUrl)};
    const store = new VoiceStore(process.argv[1], 'fixture', 'fixture');
    const pcm = Buffer.from(process.argv[2], 'base64');
    const budget = new VoiceBudget(store, {}, () => Date.UTC(2026,11,27));
    budget.reserve('gemini-helium');
    store.record('fixture','fixture','synthetic text',1);
    if (!pcm.length) process.exit(1);
    console.log('ready');
    process.stdin.resume();
  `,dir.path,pcm.toString('base64')],{env:{},stdio:['pipe','pipe','pipe']})
  const textual = spawn(process.execPath,['--input-type=module','-e',`
    console.log('waiting'); process.stdin.once('data', () => console.log('text-completed'));
  `],{env:{},stdio:['pipe','pipe','pipe']})
  const voiceExit = once(voice,'exit'), textExit = once(textual,'exit')
  t.after(() => { if (voice.exitCode === null && voice.signalCode === null) voice.kill(); if (textual.exitCode === null && textual.signalCode === null) textual.kill() })
  const lines = createInterface({input:voice.stdout}), textLines = createInterface({input:textual.stdout})
  const ready = once(lines,'line'), waiting = once(textLines,'line')
  assert.deepEqual(await ready,['ready']); assert.deepEqual(await waiting,['waiting'])
  assert.throws(() => new VoiceStore(dir.path,'fixture','fixture'))
  voice.kill('SIGKILL')
  assert.deepEqual(await voiceExit,[null,'SIGKILL'])
  const completion = once(textLines,'line')
  textual.stdin.end('finish')
  assert.deepEqual(await completion,['text-completed']); assert.deepEqual(await textExit,[0,null])
  const store = new VoiceStore(dir.path,'fixture','fixture',false)
  try {
    assert.equal(store.logs()[0].transcript,'synthetic text')
    assert.ok(store.stats('2026-12').unconfirmed>0)
    assert.equal(store.stats('2026-12').actual,0)
    assert.equal((store.db.prepare("SELECT count(*) AS n FROM pragma_table_info('voice_log') WHERE type='BLOB'").get()?.n),0)
  } finally { store.close() }
  assert.deepEqual(readdirSync(dir.path),['voice.sqlite'])
  assert.equal(readFileSync(join(dir.path,'voice.sqlite')).includes(pcm),false)
})

test('voice_startup_isolated and voice_two_node_call (host refusal and maintenance)', {timeout:10000}, async () => {
  using dir = mkdtempDisposableSync(join(tmpdir(),'voice-maintenance-'))
  const run = (host: string) => new Promise<number | null>((resolve,reject) => {
    spawn(process.execPath,[mainUrl,'purge'],{env:{VOICE_HOST:host,VOICE_STATE_DIR:dir.path},stdio:'ignore'}).on('error',reject).on('exit',resolve)
  })
  assert.equal(await run(hostname()+'-other'),1)
  assert.equal(await run(hostname()),1)
  assert.deepEqual(readdirSync(dir.path),[])
  const store = new VoiceStore(dir.path,hostname())
  store.record('old','fixture','stale',1)
  store.db.exec('UPDATE voice_log SET created=unixepoch()-2592000')
  assert.equal(await run(hostname()),1)
  assert.equal(store.db.prepare('SELECT count(*) AS n FROM voice_log').get()?.n,1)
  store.close()
  assert.equal(await run(hostname()),0)
  const reopened = new VoiceStore(dir.path,hostname(),undefined,false)
  try { assert.deepEqual(reopened.logs(),[]) } finally { reopened.close() }
})
