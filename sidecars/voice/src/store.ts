import { DatabaseSync } from 'node:sqlite'
import { randomUUID } from 'node:crypto'
import { closeSync, constants, lstatSync, openSync } from 'node:fs'
import { hostname } from 'node:os'
import { join } from 'node:path'
import type { MeteredModel, Usage } from './model_config.ts'

const retention = 30 * 86400
const applicationId = 0x41564f49
export const validAmount = (value: number) => Number.isSafeInteger(value) && value >= 0
export type Outcome = 'completed' | 'rate-limit' | 'error' | 'cancelled' | 'unknown' | 'overrun'

export class VoiceStore {
  readonly db: DatabaseSync
  private timer: NodeJS.Timeout
  private healthy = true
  available() { return this.healthy }
  constructor(directory: string, designatedHost: string, currentHost = hostname(), create = true) {
    if (!designatedHost || currentHost !== designatedHost) throw new Error('not the designated voice host')
    const dir = lstatSync(directory)
    if (!dir.isDirectory() || dir.mode & 0o077 || dir.uid !== process.getuid?.()) throw new Error('private voice state required')
    const file = join(directory, 'voice.sqlite')
    let fresh = false
    const flags = constants.O_NOFOLLOW | constants.O_RDWR
    if (create) {
      try { closeSync(openSync(file, flags | constants.O_CREAT | constants.O_EXCL, 0o600)); fresh = true }
      catch (error) { if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error }
    }
    if (!fresh) closeSync(openSync(file,flags))
    const stat = lstatSync(file)
    if (!stat.isFile() || stat.mode & 0o077 || stat.uid !== dir.uid || stat.nlink !== 1) throw new Error('private voice database required')
    this.db = new DatabaseSync(file)
    try {
      if (!fresh && this.db.prepare('PRAGMA application_id').get()?.application_id !== applicationId) throw new Error('unrecognized voice database')
      this.db.exec(`PRAGMA locking_mode=EXCLUSIVE; PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;
        BEGIN IMMEDIATE; PRAGMA application_id=${applicationId};
        CREATE TABLE IF NOT EXISTS voice_usage(
          id TEXT PRIMARY KEY, at INTEGER NOT NULL, month TEXT NOT NULL, experiment INTEGER NOT NULL,
          model TEXT NOT NULL, input_rate REAL NOT NULL, output_rate REAL NOT NULL, reserved INTEGER NOT NULL,
          actual INTEGER, input_tokens INTEGER, output_tokens INTEGER, thought_tokens INTEGER, audio_ms REAL,
          outcome TEXT NOT NULL DEFAULT 'reserved') STRICT;
        CREATE INDEX IF NOT EXISTS voice_usage_month ON voice_usage(month);
        CREATE TABLE IF NOT EXISTS voice_experiment(id INTEGER PRIMARY KEY CHECK(id=1), prior INTEGER NOT NULL CHECK(prior>=0)) STRICT;
        INSERT OR IGNORE INTO voice_experiment(id,prior) VALUES(1,0);
        CREATE TABLE IF NOT EXISTS voice_log(
          ref TEXT PRIMARY KEY, speaker TEXT, transcript TEXT, confidence REAL, created INTEGER DEFAULT (unixepoch())) STRICT;
        CREATE TABLE IF NOT EXISTS voice_requests(
          ref TEXT PRIMARY KEY, owner TEXT, channel TEXT, agent TEXT, content TEXT, decision TEXT UNIQUE,
          state TEXT, message TEXT, created INTEGER DEFAULT (unixepoch())) STRICT;
        UPDATE voice_usage SET outcome='unknown' WHERE outcome='reserved'; COMMIT;`)
      this.prune()
      this.timer = setInterval(() => { try { this.prune() } catch { this.healthy = false } },3600000).unref()
    } catch (error) { this.db.close(); throw error }
  }
  atom<T>(fn: () => T): T {
    if (!this.healthy) throw new Error('voice database unavailable')
    this.db.exec('BEGIN IMMEDIATE')
    try { const result = fn(); this.db.exec('COMMIT'); return result }
    catch (error) { try { this.db.exec('ROLLBACK') } catch { this.healthy = false }; throw error }
  }
  noteExperimentPrior(previousMicros: number) {
    if (!validAmount(previousMicros)) throw new Error('invalid prior experiment cost')
    this.atom(() => this.db.prepare('UPDATE voice_experiment SET prior=MAX(prior,?) WHERE id=1').run(previousMicros))
  }
  stats(month: string) {
    const row = this.db.prepare(`SELECT COALESCE(SUM(CASE WHEN month=? THEN COALESCE(actual,reserved) ELSE 0 END),0) AS charged,
      COALESCE(SUM(CASE WHEN month=? THEN actual ELSE 0 END),0) AS actual,
      COALESCE(SUM(CASE WHEN month=? AND actual IS NULL THEN reserved ELSE 0 END),0) AS unconfirmed,
      COALESCE(SUM(CASE WHEN experiment=1 THEN COALESCE(actual,reserved) ELSE 0 END),0) + (SELECT prior FROM voice_experiment WHERE id=1) AS experiment,
      COUNT(CASE WHEN month=? AND outcome='rate-limit' THEN 1 END) AS rateLimits FROM voice_usage`).get(month,month,month,month)
    return row as { charged: number; actual: number; unconfirmed: number; experiment: number; rateLimits: number }
  }
  reserve(at: number, month: string, model: MeteredModel, rate: { input: number; output: number },
    maximum: number, monthly: number, experimentLimit?: number) {
    return this.atom(() => {
      const totals = this.stats(month)
      if (!validAmount(maximum) || !validAmount(totals.charged) || !validAmount(totals.experiment)
        || totals.charged + maximum > monthly || (experimentLimit !== undefined && totals.experiment + maximum > experimentLimit)
        || this.db.prepare("SELECT 1 FROM voice_usage WHERE outcome='overrun' LIMIT 1").get()) throw new Error('voice budget exhausted')
      const id = randomUUID()
      this.db.prepare('INSERT INTO voice_usage(id,at,month,experiment,model,input_rate,output_rate,reserved) VALUES(?,?,?,?,?,?,?,?)')
        .run(id, at, month, Number(experimentLimit !== undefined), model, rate.input, rate.output, maximum)
      return id
    })
  }
  settle(id: string, outcome: Outcome, actual?: number, usage?: Usage) {
    this.atom(() => {
      this.db.prepare(`UPDATE voice_usage SET outcome=?,actual=?,input_tokens=?,output_tokens=?,thought_tokens=?,audio_ms=?
        WHERE id=? AND outcome='reserved'`).run(outcome,actual ?? null,usage?.inputTokens ?? null,usage?.outputTokens ?? null,
        usage?.thoughtTokens ?? null,usage?.audioMs ?? null,id)
    })
  }
  record(ref: string, speaker: string, transcript: string, confidence: number | null) {
    if (!this.healthy || typeof transcript !== 'string') throw new Error('voice records must be text')
    try { this.db.prepare('INSERT INTO voice_log(ref,speaker,transcript,confidence) VALUES(?,?,?,?)').run(ref,speaker,transcript,confidence) }
    catch (error) { this.healthy = false; throw error }
  }
  logs(now = Date.now()) {
    return this.db.prepare('SELECT ref,speaker,transcript,confidence,created FROM voice_log WHERE created>? ORDER BY created,ref').all(Math.floor(now/1000)-retention)
  }
  prune(now = Date.now()) {
    return this.atom(() => {
      const cutoff = Math.floor(now/1000)-retention
      this.db.prepare('DELETE FROM voice_requests WHERE created<=?').run(cutoff)
      this.db.prepare('DELETE FROM voice_log WHERE created<=?').run(cutoff)
    })
  }
  close() { clearInterval(this.timer); this.healthy = false; if (this.db.isOpen) this.db.close() }
}
