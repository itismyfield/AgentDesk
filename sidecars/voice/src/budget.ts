import { closeSync, constants, fstatSync, fsyncSync, lstatSync, mkdirSync, openSync, readFileSync, renameSync, rmdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { price, type MeteredModel, type Usage } from './model_config.ts'

export const defaults = { callMs: 60 * 60_000, monthlyMicros: 20_000_000, experimentMicros: 10_000_000 }
type Totals = { months: Record<string, number>; experiment: number }
const validMicros = (n: number) => Number.isSafeInteger(n) && n >= 0

export class FileBudget {
  private dir: string
  constructor(dir: string) {
    const stat = lstatSync(dir)
    if (!stat.isDirectory() || stat.uid !== process.getuid?.() || stat.mode & 0o077) throw new Error('private voice budget directory required')
    this.dir = dir
  }
  change(fn: (totals: Totals) => void) {
    const lock = join(this.dir, 'budget.lock'), file = join(this.dir, 'budget.json')
    mkdirSync(lock, { mode: 0o700 })
    try {
      let totals: Totals = { months: {}, experiment: 0 }
      let fd: number | undefined
      try {
        fd = openSync(file, constants.O_RDONLY | constants.O_NOFOLLOW)
        const stat = fstatSync(fd)
        if (!stat.isFile() || stat.uid !== process.getuid?.() || stat.mode & 0o077 || stat.size > 65_536) throw new Error()
        totals = JSON.parse(readFileSync(fd, 'utf8'))
      } catch (e) {
        if ((e as NodeJS.ErrnoException).code !== 'ENOENT') throw new Error('invalid voice budget')
      } finally { if (fd !== undefined) closeSync(fd) }
      if (!validMicros(totals.experiment) || !totals.months || Array.isArray(totals.months)
        || !Object.entries(totals.months).every(([month, value]) => /^\d{4}-\d{2}$/.test(month) && validMicros(value))) {
        throw new Error('invalid voice budget')
      }
      fn(totals)
      const pending = join(lock, 'pending')
      writeFileSync(pending, JSON.stringify(totals), { flag: 'wx', mode: 0o600, flush: true })
      renameSync(pending, file)
      const dir = openSync(this.dir, constants.O_RDONLY | constants.O_DIRECTORY)
      try { fsyncSync(dir) } finally { closeSync(dir) }
    } finally { rmdirSync(lock) }
  }
}

export interface VoiceBudgetOptions {
  callMs?: number
  monthlyMicros?: number
  experiment?: { approved: true; previousMicros: number }
}
export class VoiceBudget {
  readonly deadline: number
  private monthly: number
  private experiment?: { approved: true; previousMicros: number }
  private blocked = false
  private ledger: FileBudget
  private now: () => number
  private monotonic: () => number
  private monotonicEnd: number
  constructor(ledger: FileBudget, options: VoiceBudgetOptions = {}, now = Date.now, monotonic = () => performance.now()) {
    this.ledger = ledger
    this.now = now
    const duration = options.callMs ?? defaults.callMs
    this.monthly = options.monthlyMicros ?? defaults.monthlyMicros
    this.experiment = options.experiment ? { ...options.experiment } : undefined
    if (!validMicros(duration) || !duration || duration > 86_400_000 || !validMicros(this.monthly)
      || (this.experiment && (this.experiment.approved !== true || !validMicros(this.experiment.previousMicros)))) throw new Error('invalid voice budget settings')
    this.deadline = now() + duration
    this.monotonic = monotonic
    this.monotonicEnd = monotonic() + duration
  }
  remaining() { return this.blocked ? 0 : Math.max(0, Math.floor(Math.min(this.deadline - this.now(), this.monotonicEnd - this.monotonic()))) }
  reserve(model: MeteredModel, maxInput: number) {
    const now = this.now(), remaining = this.remaining()
    if (!remaining) throw new Error('voice budget exhausted')
    const month = new Date(now).toISOString().slice(0, 7)
    if (new Date(this.deadline).toISOString().slice(0, 7) !== month) throw new Error('voice budget month boundary')
    const rate = price(model, this.deadline)
    const maximum = Math.ceil(maxInput * rate.input + rate.maxOutput * rate.output)
    const experiment = this.experiment
    try {
      this.ledger.change(totals => {
        const previous = totals.months[month] ?? 0
        if (previous + maximum > this.monthly || (experiment &&
          experiment.previousMicros + totals.experiment + maximum > defaults.experimentMicros)) throw new Error('voice budget exhausted')
        totals.months[month] = previous + maximum
        if (experiment) totals.experiment += maximum
      })
    } catch { this.blocked = true; throw new Error('voice budget unavailable or exhausted') }
    let settled = false
    return (usage?: Usage) => {
      if (settled || !usage) return
      settled = true
      const { inputTokens, outputTokens, thoughtTokens, audioMs } = usage
      if (![inputTokens, outputTokens, thoughtTokens].every(validMicros)) { this.blocked = true; return }
      const audioTokens = audioMs === undefined ? 0 : Math.ceil(audioMs * 25 / 1000)
      const actual = Math.ceil(inputTokens * rate.input + Math.max(outputTokens + thoughtTokens, audioTokens) * rate.output)
      if (!validMicros(actual)) { this.blocked = true; return }
      if (actual > maximum) this.blocked = true
      try {
        this.ledger.change(totals => {
          const refund = maximum - actual
          if ((totals.months[month] ?? 0) < maximum || (experiment && totals.experiment < maximum)) throw new Error()
          totals.months[month] -= refund
          if (experiment) totals.experiment -= refund
        })
      } catch { this.blocked = true }
    }
  }
}
