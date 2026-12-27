import { test, type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempDisposableSync, readdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { VoiceStore } from '../src/store.ts'
import { VoiceBudget } from '../src/budget.ts'
import { classify, VoiceScope } from '../src/classify.ts'
import { answer } from '../src/answer.ts'
import { synthesize } from '../src/tts.ts'
import { modelConfig, price, type VoiceTransport } from '../src/model_config.ts'

const now = Date.UTC(2026,11,27), month = '2026-12'
const maximum = (model: Parameters<typeof price>[0]) => {
  const p = price(model,now)
  return Math.ceil(p.input*p.maxInput+p.output*p.maxOutput)
}
function directory(t: TestContext) {
  const dir = mkdtempDisposableSync(join(tmpdir(),'voice-limits-'))
  t.after(() => dir.remove())
  return dir.path
}

test('voice_budget_shared', t => {
  const dir = directory(t)
  assert.throws(() => new VoiceStore(dir,'designated','other'))
  assert.deepEqual(readdirSync(dir),[])
  let store = new VoiceStore(dir,'designated','designated')
  try {
    const limit = maximum('gemini-helium')
    const one = new VoiceBudget(store,{monthlyMicros:limit},() => now)
    const other = new VoiceBudget(store,{monthlyMicros:limit},() => now)
    one.reserve('gemini-helium')
    assert.throws(() => other.reserve('gemini-helium'))
    assert.throws(() => new VoiceStore(dir,'designated','designated'))
    store.close()
    store = new VoiceStore(dir,'designated','designated',false)
    assert.equal(store.stats(month).unconfirmed,limit)
    assert.throws(() => new VoiceBudget(store,{monthlyMicros:limit},() => now).reserve('gemini-helium'))
    assert.throws(() => new VoiceBudget(store,{experiment:{approved:true,previousMicros:10_000_000}},() => now).reserve('gemini-decision-2'))
    store.close()
    store = new VoiceStore(dir,'designated','designated',false)
    assert.equal(store.stats(month).experiment,10_000_000)
    assert.throws(() => new VoiceBudget(store,{experiment:{approved:true,previousMicros:0}},() => now).reserve('gemini-decision-2'))
  } finally { store.close() }
})

test('voice_cost_actual_and_rate_limit_separate', t => {
  const store = new VoiceStore(directory(t),'designated','designated')
  try {
    const b = new VoiceBudget(store,{},() => now)
    b.reserve('gemini-helium')({inputTokens:10,outputTokens:20,thoughtTokens:100})
    b.reserve('gemini-3.8-flash-lite-tts')(undefined,'rate-limit')
    const spent = store.stats(month)
    assert.equal(spent.actual,915)
    assert.equal(spent.unconfirmed,maximum('gemini-3.8-flash-lite-tts'))
    assert.equal(spent.charged,spent.actual+spent.unconfirmed)
    assert.equal(spent.rateLimits,1)
    assert.equal(price('gemini-3.8-flash-lite-tts',Date.UTC(2027,0,1)).output,12)
    assert.equal(price('gemini-3.8-flash-tts',Date.UTC(2027,0,1)).output,18)
  } finally { store.close() }
})

test('voice_transcript_expires', t => {
  const dir = directory(t)
  let store = new VoiceStore(dir,'designated','designated')
  try {
    store.record('old','fixture','expired text',1)
    store.record('fresh','fixture','fresh text',1)
    store.db.prepare('UPDATE voice_log SET created=? WHERE ref=?').run(Math.floor(Date.now()/1000)-30*86400,'old')
    store.db.exec("INSERT INTO voice_requests(ref,content,created) VALUES('old','old request',unixepoch()-2592000)")
    new VoiceBudget(store,{},() => now).reserve('gemini-decision-2')()
    assert.deepEqual(store.logs().map(r => r.ref),['fresh'])
    assert.equal(store.db.prepare('SELECT count(*) AS n FROM voice_log').get()?.n,2)
    store.close()
    store = new VoiceStore(dir,'designated','designated',false)
    assert.equal(store.db.prepare('SELECT count(*) AS n FROM voice_log').get()?.n,1)
    assert.equal(store.db.prepare('SELECT count(*) AS n FROM voice_requests').get()?.n,0)
    assert.equal(store.stats(month).charged,maximum('gemini-decision-2'))
  } finally { store.close() }
})

test('voice_external_opt_out', async t => {
  const store = new VoiceStore(directory(t),'designated','designated')
  try {
    const u = {userId:'owner',generation:1,text:'fixture',confidence:1}
    let calls = 0
    const io: VoiceTransport = { async decision() { calls++; throw new Error() }, async *interaction() { calls++; throw new Error() } }
    for (const scope of [
      new VoiceScope({ownerId:'owner',generation:1,ownerVerified:true,externalConsent:false},new VoiceBudget(store)),
      new VoiceScope({ownerId:'owner',generation:1,ownerVerified:false,externalConsent:true},new VoiceBudget(store)),
      new VoiceScope({ownerId:'other',generation:1,ownerVerified:true,externalConsent:true},new VoiceBudget(store)),
    ]) {
      assert.equal(await classify(scope,u,io),undefined)
      assert.equal((await answer(scope,u,modelConfig(),io,() => {})).completed,false)
      assert.deepEqual(await synthesize(scope,u,modelConfig(),'fixture',io),{error:'cancelled'})
    }
    assert.equal(calls,0)
    assert.equal(store.stats(month).charged,0)
  } finally { store.close() }
})
