import { price, type MeteredModel, type Usage } from './model_config.ts'
import { type VoiceStore, validAmount, type Outcome } from './store.ts'

export const defaults = { callMs: 60 * 60_000, monthlyMicros: 20_000_000, experimentMicros: 10_000_000 }
export interface VoiceBudgetOptions {
  callMs?: number
  monthlyMicros?: number
  experiment?: { approved: true; previousMicros: number }
}
export type Settlement = (usage?: Usage, outcome?: Outcome) => void

export class VoiceBudget {
  readonly deadline: number
  private monthly: number
  private experiment?: { approved: true; previousMicros: number }
  private blocked = false
  private monotonicEnd: number
  readonly store: VoiceStore
  private now: () => number
  private monotonic: () => number
  constructor(store: VoiceStore, options: VoiceBudgetOptions = {},
    now = Date.now, monotonic = () => performance.now()) {
    this.store = store
    this.now = now
    this.monotonic = monotonic
    const duration = options.callMs ?? defaults.callMs
    this.monthly = options.monthlyMicros ?? defaults.monthlyMicros
    this.experiment = options.experiment ? { ...options.experiment } : undefined
    if (!validAmount(duration) || !duration || duration > 86_400_000 || !validAmount(this.monthly)
      || (this.experiment && (this.experiment.approved !== true || !validAmount(this.experiment.previousMicros)))) throw new Error('invalid voice budget settings')
    if (this.experiment) store.noteExperimentPrior(this.experiment.previousMicros)
    this.deadline = now() + duration
    this.monotonicEnd = monotonic() + duration
  }
  remaining() { return this.blocked || !this.store.available() ? 0 : Math.max(0, Math.floor(Math.min(this.deadline - this.now(), this.monotonicEnd - this.monotonic()))) }
  reserve(model: MeteredModel): Settlement {
    const now = this.now(), remaining = this.remaining()
    if (!remaining) throw new Error('voice budget exhausted')
    const month = new Date(now).toISOString().slice(0,7)
    if (new Date(this.deadline).toISOString().slice(0,7) !== month) { this.blocked = true; throw new Error('voice budget month boundary') }
    const rate = price(model, this.deadline)
    const maximum = Math.ceil(rate.maxInput * rate.input + rate.maxOutput * rate.output)
    const experimentLimit = this.experiment && defaults.experimentMicros
    let id: string
    try { id = this.store.reserve(now,month,model,rate,maximum,this.monthly,experimentLimit) }
    catch { this.blocked = true; throw new Error('voice budget unavailable or exhausted') }
    let settled = false
    return (usage, outcome = 'completed') => {
      if (settled) return
      settled = true
      let actual: number | undefined
      if (usage) {
        const { inputTokens, outputTokens, thoughtTokens, audioMs } = usage
        if ([inputTokens,outputTokens,thoughtTokens].every(validAmount) &&
            (audioMs === undefined || Number.isFinite(audioMs) && audioMs >= 0)) {
          const audioTokens = audioMs === undefined ? 0 : Math.ceil(audioMs * 25 / 1000)
          const value = Math.ceil(inputTokens * rate.input + Math.max(outputTokens+thoughtTokens,audioTokens)*rate.output)
          if (validAmount(value)) actual = value
        }
        if (actual === undefined) { this.blocked = true; usage = undefined }
        else if (actual > maximum) { this.blocked = true; outcome = 'overrun' }
      }
      if (actual === undefined && outcome === 'completed') outcome = 'unknown'
      try {
        this.store.settle(id,outcome,actual,usage)
        const totals = this.store.stats(month)
        if (totals.charged >= this.monthly || (experimentLimit !== undefined && totals.experiment >= experimentLimit)) this.blocked = true
      } catch { this.blocked = true }
    }
  }
}
