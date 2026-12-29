import { randomUUID } from 'node:crypto'
import { closeSync, constants, fstatSync, lstatSync, mkdirSync, openSync } from 'node:fs'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { price, ttsModels, ttsPerMinute, type MeteredModel, type Usage } from './model_config.ts'

export const defaults = { callMs: 60 * 60_000, monthlyMicros: 20_000_000, experimentMicros: 10_000_000 }
const validMicros = (n: number) => Number.isSafeInteger(n) && n >= 0
const pacific = new Intl.DateTimeFormat('en-US', { timeZone: 'America/Los_Angeles' })
const fresh = 'created > voice_now() - 2592000'

export function prune(db: DatabaseSync) {
  db.exec(`DELETE FROM voice_requests WHERE NOT (${fresh});
    DELETE FROM voice_log WHERE NOT (${fresh}); DELETE FROM voice_answers WHERE NOT (${fresh})`)
  db.prepare('DELETE FROM identifies WHERE at<=?').run(Date.now() - 86_400_000)
}

export function openVoiceDb(dir: string, exclusive = false) {
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const stat = lstatSync(dir)
  if (!stat.isDirectory() || stat.uid !== process.getuid?.() || stat.mode & 0o077) throw new Error('private voice directory required')
  const file = join(dir, 'voice.sqlite')
  const fd = openSync(file, constants.O_RDWR | constants.O_CREAT | constants.O_NOFOLLOW, 0o600)
  try {
    const info = fstatSync(fd)
    if (!info.isFile() || info.nlink !== 1 || info.uid !== stat.uid || info.mode & 0o077) throw new Error('private voice file required')
  } finally { closeSync(fd) }
  const db = new DatabaseSync(file)
  try {
    if (exclusive) db.exec('PRAGMA locking_mode=EXCLUSIVE')
    db.function('voice_now', () => Math.floor(Date.now() / 1000))
    db.exec(`PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;
      CREATE TABLE IF NOT EXISTS identifies(at INTEGER);
      CREATE TABLE IF NOT EXISTS voice_usage(
        month TEXT, call TEXT, model TEXT, experiment INTEGER, micros INTEGER NOT NULL CHECK(micros>=0),
        input INTEGER, output INTEGER, thought INTEGER, audio_ms REAL, limited INTEGER DEFAULT 0) STRICT;
      CREATE TABLE IF NOT EXISTS voice_log(
        ref TEXT PRIMARY KEY, speaker TEXT, transcript TEXT, confidence REAL, created INTEGER DEFAULT (voice_now())) STRICT;
      CREATE TABLE IF NOT EXISTS voice_requests(
        ref TEXT PRIMARY KEY, owner TEXT, channel TEXT, agent TEXT, content TEXT, decision TEXT UNIQUE,
        state TEXT, message TEXT, created INTEGER DEFAULT (voice_now())) STRICT;
      DROP TABLE IF EXISTS voice_timing;
      CREATE TABLE IF NOT EXISTS voice_answers(
        ref TEXT PRIMARY KEY, first_text_ms REAL, first_clip_ms REAL, requests INTEGER, rejected INTEGER, audio TEXT, created INTEGER DEFAULT (voice_now())) STRICT;
      CREATE TABLE IF NOT EXISTS voice_clips(text TEXT PRIMARY KEY, settings TEXT, pcm BLOB) STRICT;
      CREATE TABLE IF NOT EXISTS voice_posts(channel TEXT, message TEXT PRIMARY KEY, created INTEGER DEFAULT (voice_now())) STRICT;
      CREATE TABLE IF NOT EXISTS voice_quota(model TEXT PRIMARY KEY, day TEXT) STRICT;
      CREATE VIEW IF NOT EXISTS recent_voice_log AS SELECT * FROM voice_log WHERE ${fresh};
      CREATE VIEW IF NOT EXISTS recent_voice_requests AS SELECT * FROM voice_requests WHERE ${fresh}`)
    if (!db.prepare("SELECT 1 FROM pragma_table_info('voice_usage') WHERE name='at'").get()) {
      db.exec(`BEGIN IMMEDIATE;
        ALTER TABLE voice_usage ADD COLUMN at INTEGER;
        ALTER TABLE voice_usage ADD COLUMN trial INTEGER;
        ALTER TABLE voice_log ADD COLUMN call TEXT;
        ALTER TABLE voice_log ADD COLUMN kind TEXT;
        ALTER TABLE voice_log ADD COLUMN shared INTEGER DEFAULT 0;
        CREATE INDEX voice_call ON voice_log(call);
        ALTER TABLE voice_answers ADD COLUMN end_ms INTEGER;
        ALTER TABLE voice_answers ADD COLUMN asr_ms INTEGER;
        ALTER TABLE voice_answers ADD COLUMN classified_ms INTEGER;
        ALTER TABLE voice_answers ADD COLUMN text_ms INTEGER;
        ALTER TABLE voice_answers ADD COLUMN sound_ms INTEGER;
        ALTER TABLE voice_answers ADD COLUMN reason INTEGER;
        ALTER TABLE voice_clips RENAME TO previous_clips;
        CREATE TABLE voice_clips(text TEXT, settings TEXT, pcm BLOB, gain REAL, pitch REAL, PRIMARY KEY(text,settings)) STRICT;
        INSERT INTO voice_clips(text,settings,pcm) SELECT text,settings,pcm FROM previous_clips;
        DROP TABLE previous_clips;
        COMMIT`)
    }
    prune(db)
    return db
  } catch (error) { db.close(); throw error }
}

export interface VoiceBudgetOptions {
  trial?: boolean
  callMs?: number
  monthlyMicros?: number
  experiment?: { approved: true; previousMicros: number }
  onLimit?: () => void
}
export class VoiceBudget {
  readonly deadline: number
  readonly db: DatabaseSync
  readonly callId = randomUUID()
  private month: string
  private monthly: number
  private experiment?: { approved: true; previousMicros: number }
  private blocked = false
  private onLimit?: () => void
  private trial: boolean
  private selected?: typeof ttsModels[number]
  private synthesized: number[] = []
  private now: () => number
  private monotonic: () => number
  private monotonicEnd: number
  constructor(db: DatabaseSync, options: VoiceBudgetOptions = {}, now = Date.now, monotonic = () => performance.now()) {
    this.db = db
    this.trial = !!options.trial
    this.now = now
    this.onLimit = options.onLimit
    const duration = options.callMs ?? defaults.callMs
    this.monthly = options.monthlyMicros ?? defaults.monthlyMicros
    this.experiment = options.experiment ? { ...options.experiment } : undefined
    if (!validMicros(duration) || !duration || duration > 86_400_000 || !validMicros(this.monthly)
      || (this.experiment && (this.experiment.approved !== true || !validMicros(this.experiment.previousMicros)))) throw new Error('invalid voice budget settings')
    const start = new Date(now())
    this.month = start.toISOString().slice(0, 7)
    this.deadline = Math.min(+start + duration, Date.UTC(start.getUTCFullYear(), start.getUTCMonth() + 1, 1))
    this.monotonic = monotonic
    this.monotonicEnd = monotonic() + this.deadline - +start
  }
  private block() {
    if (this.blocked) return
    this.blocked = true
    this.onLimit?.()
  }
  remaining() { return this.blocked ? 0 : Math.max(0, Math.floor(Math.min(this.deadline - this.now(), this.monotonicEnd - this.monotonic()))) }
  spareSyntheses() { return ttsPerMinute - this.synthesized.filter(at => at > this.now() - 60_000).length }
  private quotaDay() { return pacific.format(this.now()) }
  exhaust(model: MeteredModel) {
    this.db.prepare('INSERT OR REPLACE INTO voice_quota(model,day) VALUES(?,?)').run(model, this.quotaDay())
    if (this.selected === model) this.ttsModel(this.selected)
  }
  private used(model?: string) {
    const day = this.quotaDay()
    if (model && this.db.prepare('SELECT 1 FROM voice_quota WHERE model=? AND day=?').get(model, day)) return 100
    const rows = this.db.prepare('SELECT at FROM voice_usage WHERE at>? AND (model=? OR (? IS NULL AND trial=1))')
      .all(this.now() - 25 * 3600_000, model ?? null, model ?? null)
    return rows.filter(r => pacific.format(Number(r.at)) === day).length
  }
  available(model: typeof ttsModels[number]) {
    return Math.max(0, Math.min(100 - this.used(model), this.trial ? 6 - this.used() : Infinity))
  }
  ttsModel(preferred: typeof ttsModels[number]) {
    const current = this.selected ?? preferred
    const next = [current, ...ttsModels].find(m => this.available(m) > 0)
    this.selected = next ?? current
    return next
  }
  get voiceModel() { return this.selected }
  totals() {
    const row = this.db.prepare(`SELECT coalesce(sum(micros) FILTER (WHERE month=?),0) AS monthly,
      coalesce(sum(micros) FILTER (WHERE experiment=1),0) AS experiments FROM voice_usage`).get(this.month)!
    return { monthly: Number(row.monthly), experiments: Number(row.experiments) + (this.experiment?.previousMicros ?? 0) }
  }
  usage() {
    return this.db.prepare(`SELECT model,sum(micros) AS charged,sum(limited) AS limited,count(input) AS generated,
      sum(input) AS input,sum(output) AS output,sum(thought) AS thought,sum(audio_ms) AS audio_ms,
      sum(CASE WHEN input IS NOT NULL THEN micros ELSE 0 END) AS measured
      FROM voice_usage WHERE call=? GROUP BY model`).all(this.callId)
  }
  reserve(model: MeteredModel, maxInput: number) {
    const now = this.now(), remaining = this.remaining()
    if (!remaining || !validMicros(maxInput)) throw new Error('voice budget exhausted')
    if (new Date(now).toISOString().slice(0, 7) !== this.month) {
      this.block()
      throw new Error('voice budget month changed')
    }
    const tts = ttsModels.find(m => m === model)
    if (tts && this.available(tts) <= 0) throw new Error('voice synthesis quota exhausted')
    const rate = price(model, now)
    const maximum = Math.ceil(maxInput * rate.input + rate.maxOutput * rate.output)
    const experiment = this.experiment
    let id: number | bigint
    try {
      const row = this.db.prepare(`INSERT INTO voice_usage(month,call,model,experiment,micros,at,trial)
        SELECT ?,?,?,?,?,?,? WHERE (SELECT coalesce(sum(micros),0) FROM voice_usage WHERE month=?)<=?
        AND (?=0 OR (SELECT coalesce(sum(micros),0) FROM voice_usage WHERE experiment=1)<=?)`)
        .run(this.month, this.callId, model, Number(!!experiment), maximum, now, Number(!!tts && this.trial), this.month, this.monthly - maximum,
          Number(!!experiment), defaults.experimentMicros - (experiment?.previousMicros ?? 0) - maximum)
      if (!row.changes || !validMicros(maximum)) throw new Error()
      id = row.lastInsertRowid
    } catch { this.block(); throw new Error('voice budget unavailable or exhausted') }
    if (tts) {
      this.synthesized = [...this.synthesized.slice(1 - ttsPerMinute), now]
      if (this.selected === tts && !this.available(tts)) this.ttsModel(tts)
    }
    return (usage?: Usage, status?: number, rejected = false) => {
      try {
        if (status === 429) this.db.prepare('UPDATE voice_usage SET limited=1,micros=CASE WHEN ? THEN 0 ELSE micros END WHERE rowid=? AND input IS NULL AND limited=0').run(Number(rejected && !usage), id)
        if (usage) {
          const { inputTokens, outputTokens, thoughtTokens, audioMs = 0 } = usage
          const audioTokens = Math.ceil(audioMs * 25 / 1000)
          const actual = Math.ceil(inputTokens * rate.input + Math.max(outputTokens + thoughtTokens, audioTokens) * rate.output)
          if (![inputTokens, outputTokens, thoughtTokens, actual].every(validMicros) || audioMs < 0) return this.block()
          const changed = this.db.prepare(`UPDATE voice_usage SET micros=?,input=?,output=?,thought=?,audio_ms=?
            WHERE rowid=? AND input IS NULL AND limited=0`).run(actual, inputTokens, outputTokens, thoughtTokens, audioMs, id)
          if (changed.changes && actual > maximum) this.block()
        }
        const totals = this.totals()
        if (totals.monthly >= this.monthly || (experiment && totals.experiments >= defaults.experimentMicros)) this.block()
      } catch { this.block() }
    }
  }
}
