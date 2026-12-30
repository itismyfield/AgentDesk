import { Store, type Job, unknown } from './store.js'
import { DotEvents, Locks } from './events.js'
import { contract, replyPost, type Hooks } from './transport.js'
import { timeout } from './config.js'

const pendingNotice = 'The remote wake could not be confirmed. The request remains open until its deadline.'
const delays = [1000, 4000]
export class Mailbox {
  readonly events: DotEvents
  readonly locks = new Locks()
  private timer?: NodeJS.Timeout
  private cleaning?: Promise<void>
  private stopped = false
  constructor(
    readonly s: Store,
    readonly hooks: Hooks,
  ) {
    this.events = new DotEvents(s, hooks)
  }
  private notice(rid: string) {
    this.s.intent(rid, 'progress', pendingNotice, this.hooks.now())
  }
  private finish(j: Job, code: number, notify: boolean) {
    this.s.atom(() => {
      this.s.settle(j, code)
      if (notify) this.notice(j.rid)
    })
    return code
  }
  private async send(id: string) {
    const j = this.s.job(id)
    if (!j) return 404
    if (j.result) return j.result
    const now = this.hooks.now(),
      publish = j.kind === 'publish',
      b = publish ? undefined : this.s.box(j.rid, j.owner),
      expires = publish ? Number.MAX_SAFE_INTEGER : b?.expires ?? 0,
      table = j.extended ? 'outgoing' : 'jobs'
    if (!publish && (!b || b.phase)) return this.finish(j, 410, false)
    if (expires <= now) {
      this.s.expire(now)
      return this.s.job(id)?.result ?? 410
    }
    if (j.due > now || !this.s.one('SELECT id FROM ready WHERE id=?', id)) return 202
    const notify = j.kind === 'wake'
    if (notify && j.tries > delays.length) return this.finish(j, unknown, true)
    const ms = Math.min(timeout, expires - now),
      wait = delays[j.tries] ?? (notify ? 0 : delays[delays.length - 1])
    const claim = this.s.run(
      `UPDATE ${table} SET tries=tries+1,due=? WHERE id=? AND result=0 AND tries=? AND due<=?`,
      Math.min(expires, now + ms + wait),
      id,
      j.tries,
      now,
    )
    if (!claim.changes) return 202
    let status: number
    try {
      if (notify) status = await this.events.send(b!, j.id)
      else {
        const text = this.s.open(id, j.body!)
        const cfg = this.s.cfg
        const pickup = this.s.pickups.get(j.owner)
        const compatible = async () => {
          const peer = await contract(cfg, pickup)
          return publish ? peer.publish : text.length <= peer.maxLength
        }
        const extended = publish || text.length > 1600
        if (extended && !(await compatible())) throw new Error('waiting for compatible mailbox')
        const kind = pickup ? 'pickle_' + j.kind : j.kind
        const service = pickup?.service
        const body = publish
          ? { publication_id: j.rid.slice(4), text, service }
          : { request_id: j.rid, kind, text, service: service === 'pickle' ? undefined : service }
        const remaining = Math.min(ms, expires - this.hooks.now())
        if (remaining <= 0) return this.finish(j, 410, false)
        status = (await replyPost(cfg, JSON.stringify(body), remaining, publish ? '/publish' : '/replies', pickup)).status
        if (extended && [400, 403, 404, 413].includes(status) && !(await compatible())) status = 503
      }
    } catch {
      status = 0
    }
    if (notify ? status >= 200 && status < 300 : status === 204) return this.finish(j, 204, false)
    const timedOut = status === 0 || (notify && status === 408)
    const quota = publish && status === 429 && j.tries > 0
    const retry = quota || timedOut || (notify ? status >= 500 && status < 600 : status === 503)
    if (retry && (!notify || j.tries < delays.length) && this.hooks.now() < expires) {
      this.s.atom(() => {
        this.s.run(`UPDATE ${table} SET due=? WHERE id=?`, Math.min(expires, this.hooks.now() + (quota ? 3_600_000 : wait)), id)
        if (notify && timedOut) this.notice(j.rid)
      })
      return 202
    }
    return this.finish(j, [400, 401, 403, 404, 409, 410, 429].includes(status) ? status : unknown, notify)
  }
  async write(rid: string, kind: 'progress' | 'final' | 'publish', text: string, pickup?: { owner: string, authorized: () => boolean }) {
    if (pickup && kind !== 'publish' && !this.s.box(rid, pickup.owner)) return 404
    return this.locks.run(rid, async () => {
      if (pickup && !pickup.authorized()) return 404
      const owner = pickup?.owner ?? this.s.dot
      const intent = this.s.atom(() => this.s.intent(rid, kind, text, this.hooks.now(), owner))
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
      `SELECT j.id,j.rid,j.due FROM ready j WHERE j.owner IN (${this.s.owners.map(() => '?').join(',')})
       ORDER BY j.due,j.seq`,
    )
    let due = this.s.one<{ at: number | null }>(
      'SELECT min(at) AS at FROM (SELECT expires AS at FROM boxes WHERE phase=0 UNION ALL SELECT expires FROM subs WHERE expires>?)',
      now,
    )?.at ?? now + 60_000
    for (const j of jobs.iterate(...this.s.owners)) {
      const rid = String(j.rid)
      if (this.locks.busy(rid)) continue
      if (Number(j.due) > now || pending.length === 32) {
        due = Math.min(due, Number(j.due))
        break
      }
      pending.push(this.locks.run(rid, () => this.send(String(j.id))).finally(() => this.kick()))
    }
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
    await this.cleaning
    await this.locks.idle()
    this.s.db.close()
  }
}
