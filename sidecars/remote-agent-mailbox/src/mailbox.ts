import { Store, type Box, type Job, unknown } from './store.js'
import { DotEvents, Locks } from './events.js'
import { OhEasy } from './oheasy.js'
import { wakeRoutine } from './routine.js'
import { replyPost, type Hooks } from './transport.js'
import { timeout } from './config.js'

const pendingNotice = 'The remote wake could not be confirmed. The request remains open until its deadline.'
const delays = [1000, 4000]
export class Mailbox {
  readonly events: DotEvents
  readonly locks = new Locks()
  private readonly pickle?: OhEasy
  private timer?: NodeJS.Timeout
  private cleaning?: Promise<void>
  private stopped = false
  constructor(
    readonly s: Store,
    readonly hooks: Hooks,
  ) {
    this.events = new DotEvents(s, hooks)
    const { pickle } = s.cfg
    if (pickle) this.pickle = new OhEasy(pickle, s.principals.get('pickle')!, s, hooks, this)
  }
  private notice(rid: string) {
    const b = this.s.activeBox(rid)
    if (b) this.s.intent(b.owner, rid, 'progress', pendingNotice, this.hooks.now())
  }
  finish(j: Job, code: number, notify: boolean) {
    this.s.atom(() => {
      this.s.settle(j, code)
      if (notify) this.notice(j.rid)
    })
    return code
  }
  private async wake(b: Box, eventId: string, ms: number) {
    if (b.service !== 'grokbot') return this.events.send(b, eventId)
    if (this.s.routineRefused()) return 403
    const { status } = await wakeRoutine(this.s.cfg.grok!, this.hooks, b.id, ms)
    if (status === 401 || status === 403) this.s.refuseRoutine()
    return status
  }
  private async send(id: string) {
    const j = this.s.job(id)
    if (!j) return 404
    if (j.result) return j.result
    const now = this.hooks.now(),
      b = this.s.activeBox(j.rid)
    if (!b || b.phase) return this.finish(j, 410, false)
    if (b.expires <= now) {
      this.s.expire(now)
      return this.s.job(id)?.result ?? 410
    }
    if (j.due > now || !this.s.one('SELECT id FROM ready WHERE id=?', id)) return 202
    const notify = j.kind === 'wake',
      retries = b.service === 'grokbot' ? 0 : delays.length
    if (notify && j.tries > retries) return this.finish(j, unknown, true)
    const ms = Math.min(timeout, b.expires - now),
      wait = delays[j.tries] ?? (notify ? 0 : delays[delays.length - 1])
    const claim = this.s.run(
      'UPDATE jobs SET tries=tries+1,due=? WHERE id=? AND result=0 AND tries=? AND due<=?',
      Math.min(b.expires, now + ms + wait),
      id,
      j.tries,
      now,
    )
    if (!claim.changes) return 202
    let status: number
    try {
      status =
        notify
          ? await this.wake(b, j.id, ms)
          : (
              await replyPost(
                this.s.cfg,
                JSON.stringify({ request_id: b.id, kind: j.kind, text: this.s.open(id, j.body!) }),
                ms,
              )
            ).status
    } catch {
      status = 0
    }
    if (notify ? status >= 200 && status < 300 : status === 204) return this.finish(j, 204, false)
    const timedOut = status === 0 || (notify && status === 408)
    const retry = timedOut || (notify ? status >= 500 && status < 600 : status === 503)
    if (retry && (!notify || j.tries < retries) && this.hooks.now() < b.expires) {
      this.s.atom(() => {
        this.s.run('UPDATE jobs SET due=? WHERE id=?', Math.min(b.expires, this.hooks.now() + wait), id)
        if (notify && timedOut) this.notice(j.rid)
      })
      return 202
    }
    return this.finish(j, [400, 401, 403, 404, 409, 410, 429].includes(status) ? status : unknown, notify)
  }
  async write(principal: string, rid: string, kind: 'progress' | 'final', text: string, leading?: string[]) {
    return this.locks.run(rid, async () => {
      const intent = this.s.atom(() => this.s.intent(principal, rid, kind, text, this.hooks.now(), leading))
      const result = typeof intent === 'number' ? intent : await this.send(intent.id)
      this.kick()
      return result
    })
  }
  private async dispatch() {
    if (this.stopped) return
    const now = this.hooks.now()
    this.s.expire(now)
    this.cleaning ??= this.events.clean().finally(() => { this.cleaning = undefined })
    const pending: Promise<number>[] = []
    const jobs = this.s.db.prepare(
      `SELECT j.id,j.rid,j.due FROM ready j JOIN boxes b ON b.id=j.rid
       WHERE b.owner IN (SELECT value FROM json_each(?)) AND NOT (j.kind='wake' AND b.service='pickle')
       ORDER BY j.due,j.seq`,
    )
    let due = this.s.one<{ at: number | null }>(
      'SELECT min(at) AS at FROM (SELECT expires AS at FROM boxes WHERE phase=0 UNION ALL SELECT expires FROM subs WHERE expires>?)',
      now,
    )?.at ?? now + 60_000
    for (const j of jobs.iterate(JSON.stringify([...this.s.principals.values()]))) {
      const rid = String(j.rid)
      if (this.locks.busy(rid)) continue
      if (Number(j.due) > now || pending.length === 32) {
        due = Math.min(due, Number(j.due))
        break
      }
      pending.push(this.locks.run(rid, () => this.send(String(j.id))).finally(() => this.kick()))
    }
    due = Math.min(due, this.pickle?.advance(now) ?? due)
    this.kick(Math.max(1, Math.min(60_000, due - now)))
    await Promise.all([this.cleaning, ...pending])
  }
  async flush() {
    await this.dispatch()
    await this.locks.idle()
  }
  kick(ms = 1) {
    if (this.stopped) return
    clearTimeout(this.timer)
    this.timer = setTimeout(() => {
      void this.dispatch().catch(() => this.kick(1000))
    }, ms)
    this.timer.unref()
  }
  async close() {
    this.stopped = true
    clearTimeout(this.timer)
    await this.pickle?.close()
    await this.cleaning
    await this.locks.idle()
    this.s.db.close()
  }
}
